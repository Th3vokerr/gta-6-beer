//! `BEER_METRICS=<file.csv>`: one line per title frame, for comparing builds
//! and switches.
//!
//! The log's frame line averages a second, and its times-between-presents
//! line gives percentiles per stretch, which do not add up across a run. A
//! line a frame gives the true slowest 1% over any stretch, and the memory
//! columns show whether anything grows over a long session.
//!
//! Columns:
//! - `t_s`: seconds since the first line;
//! - `frame_ms`: time since the title's last present returned;
//! - `draws`: the title's draws in that frame;
//! - `loading`: 1 while the start's pipeline hold is on;
//! - memory, MB, sampled once a second (so repeated within it):
//!   - the system's count: card memory in use, its budget, the PC's memory
//!     shared with the card in use;
//!   - the layer's count on the card: in all, streamed textures (of them the
//!     kept mip textures), texture objects, title memory copies, the shared
//!     alias pool, free space in the layer's heaps;
//!   - the process: working set and committed bytes;
//! - `flip`: with `BEER_FLIP`, the switch's phase (0 its own value, 1 the
//!   other; `crate::flip`), else empty.
//!
//! Rows are buffered and written once a second from the frame line, so the
//! present path only formats a short line. Nothing happens when the switch
//! is unset (one load of a `OnceLock`).

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::hostmem::{Place, Pool};

const HEADER: &str = "t_s,frame_ms,draws,loading,card_used_mb,card_budget_mb,shared_used_mb,layer_card_mb,\
                      streamed_mb,kept_mips_mb,textures_mb,copies_mb,alias_pool_mb,heaps_free_mb,working_set_mb,\
                      commit_mb,flip\n";

/// The memory columns, as text, from the last sample.
const MEMORY_COLUMNS: usize = 12;

/// The file, and under the lock the present path takes: the rows not yet
/// written and the last memory sample.
struct Out {
    file: std::fs::File,
    rows: Mutex<Rows>,
}

struct Rows {
    start: Instant,
    text: String,
    memory: String,
}

fn out() -> Option<&'static Out> {
    static OUT: OnceLock<Option<Out>> = OnceLock::new();
    OUT.get_or_init(|| {
        let path = std::env::var_os("BEER_METRICS").filter(|p| !p.is_empty())?;
        let path = std::path::PathBuf::from(path);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::File::create(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(HEADER.as_bytes()) {
                    tracing::warn!(path = %path.display(), error = %e, "metrics (BEER_METRICS): the file could not be written; off");
                    return None;
                }
                tracing::info!(path = %path.display(), "metrics (BEER_METRICS): a line per frame");
                let memory = vec![""; MEMORY_COLUMNS].join(",");
                let rows = Rows { start: Instant::now(), text: String::with_capacity(8 << 10), memory };
                Some(Out { file, rows: Mutex::new(rows) })
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "metrics (BEER_METRICS): the file could not be made; off");
                None
            }
        }
    })
    .as_ref()
}

/// Seconds since the first line's clock began (the `t_s` column), if the
/// file is written.
pub(crate) fn now_s() -> Option<f64> {
    let out = out()?;
    Some(out.rows.lock().unwrap_or_else(|e| e.into_inner()).start.elapsed().as_secs_f64())
}

/// A title frame: `frame_us` since the last present, `draws` in it, and the
/// phase of `BEER_FLIP` (`crate::flip::tick`).
pub(crate) fn frame(frame_us: u32, draws: u64, flip: Option<u8>) {
    let Some(out) = out() else { return };
    let loading = crate::pipeline::startup_active();
    let mut r = out.rows.lock().unwrap_or_else(|e| e.into_inner());
    let Rows { start, text, memory } = &mut *r;
    let _ = write!(
        text,
        "{:.3},{:.2},{},{},{},",
        start.elapsed().as_secs_f64(),
        f64::from(frame_us) / 1e3,
        draws,
        u8::from(loading),
        memory
    );
    if let Some(phase) = flip {
        let _ = write!(text, "{phase}");
    }
    text.push('\n');
}

/// Once a second (the frame line's): takes the memory sample and writes the
/// buffered rows.
pub(crate) fn second() {
    let Some(out) = out() else { return };
    let memory = sample();
    let text = {
        let mut r = out.rows.lock().unwrap_or_else(|e| e.into_inner());
        r.memory = memory;
        std::mem::take(&mut r.text)
    };
    // Written outside the lock the present path takes, so a slow disk holds
    // only this thread; lines stay whole, as only this thread writes.
    if !text.is_empty()
        && let Err(e) = (&out.file).write_all(text.as_bytes())
    {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(error = %e, "metrics (BEER_METRICS): a write failed (said once)");
        }
    }
}

/// The memory columns, as text.
fn sample() -> String {
    let mb = |b: u64| b >> 20;
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    let a = crate::hostmem::now();
    let card = |p: Pool| a.pools[p as usize][Place::Card as usize];
    let (working_set, commit) = process_memory();
    let mut s = String::with_capacity(96);
    match groups {
        Some([own, shared]) => {
            let _ = write!(s, "{},{},{}", mb(own[1]), mb(own[0]), mb(shared[1]));
        }
        None => s.push_str(",,"),
    }
    let _ = write!(
        s,
        ",{},{},{},{},{},{},{},{},{}",
        mb(a.total(Place::Card)),
        mb(card(Pool::Streamed)),
        mb(crate::mips::kept_bytes()),
        mb(card(Pool::Textures)),
        mb(card(Pool::Copies)),
        mb(card(Pool::AliasPool)),
        mb(a.free[Place::Card as usize]),
        mb(working_set),
        mb(commit),
    );
    s
}

/// The process's memory in bytes: in physical memory, and committed
/// (private bytes).
fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_has_a_name_for_every_column() {
        let names = HEADER.trim_end().split(',').count();
        // t_s, frame_ms, draws, loading, the memory columns, flip.
        assert_eq!(names, 4 + MEMORY_COLUMNS + 1);
        let empty = vec![""; MEMORY_COLUMNS].join(",");
        assert_eq!(empty.split(',').count(), MEMORY_COLUMNS);
    }
}
