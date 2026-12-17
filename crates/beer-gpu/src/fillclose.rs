//! Fills of a list's upload memory done at the list's close, on the thread
//! that records it, instead of by the submitting thread at submission.
//! A fill the close does not take stays a step of the submission.
//!
//! Which fills ([`rule`]): those of table constant views always; with
//! `BEER_PREP_AT_CLOSE=1` (off by default) also root constant views not on
//! 256 bytes and texture copies' source footprints, both by the same rule
//! as a table's (their source in the transient pool), and the blocks the
//! list handed out to the title (`allocate_upload`): memory of the list's
//! own, which only the title's pointer writes, so no step of a submission,
//! no flight and no other list orders against it either. With it too, host
//! work that reads title memory into the list's own (rectangles' vertices
//! expanded into its scratch memory, `crate::draw`), by the same rule as a
//! table's fill ([`read_rule`]).
//!
//! A table's constant view reads its bytes from the list's scratch memory,
//! filled from title memory (`draw.rs` `table_constants`). A fill whose
//! source lies in the transient pool, the one reservation labelled GPU
//! execute-read (`crate::regions::in_execute_read`), is done when the
//! title closes the list (`HostList::close`, at the title's Close or at a
//! cut): the GPU never writes that memory, so no title copy, shader or
//! flight changes it and no step of a submission orders against it; its
//! pages are reused only once the GPU passed the submission that released
//! them; the title's upload functions write a range before they bind it;
//! and what the title hands its callers to write is written by the
//! recording context before it closes the list (the premise; the check
//! below counts it).
//!
//! What stays for the submission, as it depends on the order of
//! submissions: a fill whose source is elsewhere in title memory, which a
//! title buffer copy, work at an earlier submission or an earlier flight's
//! shaders (merged back at its landing) may still write before this list
//! is submitted; and every other step (`crate::host` `Step`): title copies
//! and work that may write title memory, refreshes of the host copies that
//! lists in the air read, shader writes declared against those copies, and
//! host work done at the submission on purpose (retirements, marks).

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Since the last report: fills done at a close and their bytes, their
/// microseconds summed over threads, the closes that did any; fills left
/// to the submission with the source outside the transient pool, and the
/// bytes of those left; fills held for a
/// close that the submission did (no close came); the check's fills
/// compared, different and their bytes that differ.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

#[cfg(feature = "diagnostics")]
mod at {
    pub(super) const DONE: usize = 0;
    pub(super) const DONE_BYTES: usize = 1;
    pub(super) const DONE_US: usize = 2;
    pub(super) const CLOSES: usize = 3;
    pub(super) const LEFT_ELSEWHERE: usize = 4;
    pub(super) const LEFT: usize = 5;
    pub(super) const LEFT_BYTES: usize = 6;
    pub(super) const UNCLOSED: usize = 7;
    pub(super) const COMPARED: usize = 8;
    pub(super) const DIFFERENT: usize = 9;
    pub(super) const DIFFERENT_BYTES: usize = 10;
}

#[cfg(feature = "diagnostics")]
fn add(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// `BEER_PREP_AT_CLOSE=1`: more of a list's fills at its close ([`rule`]).
pub(crate) fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::opted_in("BEER_PREP_AT_CLOSE");
        if on {
            tracing::info!(
                "prep at close (BEER_PREP_AT_CLOSE): fills of root constant views and texture copy footprints and \
                 rectangles' vertices from the transient pool, and fills of the blocks a list handed out, done at the \
                 list's close on its recording thread"
            );
        }
        on
    })
}

/// Where a fill is done ([`rule`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Where {
    /// At its list's close, on the recording thread.
    Close,
    /// By the submission: not a fill (a title copy writes title memory).
    NotAFill,
    /// By the submission: `BEER_PREP_AT_CLOSE` is off for its kind.
    Off,
    /// By the submission: its source lies outside the transient pool, where
    /// what is written before the submission depends on the order of
    /// submissions.
    Elsewhere,
}

/// Where a fill made by `from` is done: `wanted` is
/// `BEER_PREP_AT_CLOSE`, `execute_read` whether its source lies in the
/// transient pool (asked only where it matters).
fn rule(from: crate::host::StepFrom, wanted: bool, execute_read: impl FnOnce() -> bool) -> Where {
    use crate::host::StepFrom;
    match from {
        StepFrom::CopyRegion | StepFrom::CopyResource => Where::NotAFill,
        // The list's own memory, which only the title writes.
        StepFrom::FillUpload if wanted => Where::Close,
        StepFrom::FillRoot | StepFrom::FillFootprint | StepFrom::FillUpload if !wanted => Where::Off,
        StepFrom::FillTable | StepFrom::FillRoot | StepFrom::FillFootprint | StepFrom::FillUpload => {
            if execute_read() { Where::Close } else { Where::Elsewhere }
        }
    }
}

/// Where host work reading `[src, src + len)` of title memory into the
/// list's own memory is done (`crate::host` `Step::HostRead`): with
/// `wanted`, by its source as a table's fill.
fn read_rule(wanted: bool, execute_read: impl FnOnce() -> bool) -> Where {
    if !wanted {
        Where::Off
    } else if execute_read() {
        Where::Close
    } else {
        Where::Elsewhere
    }
}

/// Host work held for the close: its source (address, bytes) and the work.
type Read = (usize, usize, Box<dyn Fn() + Send>);

/// A list's fills held for its close: (destination in its scratch memory,
/// source in title memory or in a block of the list's, bytes, what made
/// it); with the check, the bytes each copied and where they are kept.
#[derive(Default)]
pub(crate) struct AtClose {
    fills: Vec<(usize, usize, usize, crate::host::StepFrom)>,
    /// Host work reading title memory into the list's own ([`read_rule`]).
    reads: Vec<Read>,
    #[cfg(feature = "diagnostics")]
    kept: Vec<u8>,
    /// (source, bytes, offset in `kept`).
    #[cfg(feature = "diagnostics")]
    copied: Vec<(usize, usize, usize)>,
}

impl AtClose {
    /// Whether a fill of `len` bytes from `src` (made by `from`) is held for
    /// the close, then held; else it stays a step of the submission.
    pub(crate) fn hold(&mut self, dst: usize, src: usize, len: usize, from: crate::host::StepFrom) -> bool {
        match rule(from, wanted(), || crate::regions::in_execute_read(src, len)) {
            Where::Close => {
                self.fills.push((dst, src, len, from));
                true
            }
            Where::Elsewhere => {
                #[cfg(feature = "diagnostics")]
                {
                    add(at::LEFT_ELSEWHERE, 1);
                    add(at::LEFT, 1);
                    add(at::LEFT_BYTES, len as u64);
                }
                false
            }
            Where::NotAFill | Where::Off => false,
        }
    }

    /// Whether host work reading `[src, src + len)` into the list's own
    /// memory is held for the close, then held (`None`); else the work back,
    /// a step of the submission.
    pub(crate) fn hold_read(
        &mut self,
        src: usize,
        len: usize,
        work: Box<dyn Fn() + Send>,
    ) -> Option<Box<dyn Fn() + Send>> {
        match read_rule(wanted(), || crate::regions::in_execute_read(src, len)) {
            Where::Close => {
                self.reads.push((src, len, work));
                None
            }
            _ => Some(work),
        }
    }

    /// The held fills, done now on this thread: at the list's close, or
    /// (`closed` false) by the submission for a list that came to it
    /// without one.
    pub(crate) fn run(&mut self, closed: bool) {
        self.run_reads(closed);
        if self.fills.is_empty() {
            return;
        }
        let _zone = beer_tracy::zone!("list: fills held for the close");
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        for &(dst, src, len, from) in &self.fills {
            #[cfg(not(feature = "diagnostics"))]
            let _ = from;
            // Its source in place where views the runtime mapped show it
            // (`crate::safecopy::read`), as the step at submission reads it.
            let read = crate::safecopy::step();
            // With the check, the bytes are kept for [`Self::check`].
            #[cfg(feature = "diagnostics")]
            {
                let offset = self.kept.len();
                self.kept.resize(offset + len, 0);
                crate::host::copy_mapped(self.kept[offset..].as_mut_ptr(), src as *const u8, len, false);
                // SAFETY: `dst` is `len` bytes of the list's scratch memory,
                // which it holds until its reset; `kept` is ours.
                unsafe { std::ptr::copy_nonoverlapping(self.kept[offset..].as_ptr(), dst as *mut u8, len) };
                self.copied.push((src, len, offset));
            }
            #[cfg(not(feature = "diagnostics"))]
            crate::host::copy_mapped(dst as *mut u8, src as *const u8, len, false);
            #[cfg(feature = "diagnostics")]
            crate::safecopy::count_step(from, read.how(), len);
            drop(read);
            #[cfg(feature = "diagnostics")]
            add(if closed { at::DONE_BYTES } else { at::LEFT_BYTES }, len as u64);
        }
        #[cfg(feature = "diagnostics")]
        {
            let n = self.fills.len() as u64;
            if closed {
                add(at::DONE, n);
                add(at::CLOSES, 1);
                add(at::DONE_US, started.elapsed().as_micros() as u64);
            } else {
                add(at::UNCLOSED, n);
                add(at::LEFT, n);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = closed;
        self.fills.clear();
    }

    /// The held host work, done now on this thread (as [`Self::run`]).
    fn run_reads(&mut self, closed: bool) {
        if self.reads.is_empty() {
            return;
        }
        let _zone = beer_tracy::zone!("list: host work held for the close");
        #[cfg(not(feature = "diagnostics"))]
        let _ = closed;
        for (src, len, work) in &self.reads {
            let (src, len) = (*src, *len);
            #[cfg(not(feature = "diagnostics"))]
            let _ = (src, len);
            // With the check, the source as read now is kept for
            // [`Self::check`], as a fill's bytes are.
            #[cfg(feature = "diagnostics")]
            {
                let offset = self.kept.len();
                self.kept.resize(offset + len, 0);
                let read = crate::safecopy::step();
                crate::host::copy_mapped(self.kept[offset..].as_mut_ptr(), src as *const u8, len, false);
                drop(read);
                self.copied.push((src, len, offset));
                add(if closed { at::DONE_BYTES } else { at::LEFT_BYTES }, len as u64);
            }
            work();
        }
        self.reads.clear();
    }

    /// Diagnostics builds, at the list's submission: each fill's bytes, kept
    /// at the close, against its source now, which the fill at submission
    /// would copy.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn check(&mut self) {
        if self.copied.is_empty() {
            return;
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        let mut now: Vec<u8> = Vec::new();
        for &(src, len, offset) in &self.copied {
            now.clear();
            now.resize(len, 0);
            // Read as the fill at submission reads it.
            let read = crate::safecopy::step();
            crate::host::copy_mapped(now.as_mut_ptr(), src as *const u8, len, false);
            drop(read);
            add(at::COMPARED, 1);
            let then = &self.kept[offset..offset + len];
            if then != now.as_slice() {
                let differ = then.iter().zip(&now).filter(|(a, b)| a != b).count();
                let first = then.iter().zip(&now).position(|(a, b)| a != b).unwrap_or(0);
                add(at::DIFFERENT, 1);
                add(at::DIFFERENT_BYTES, differ as u64);
                if SAID.fetch_add(1, Relaxed) < 16 {
                    tracing::warn!(
                        "fills at a list's close: one filled at its list's close differs from its source at \
                         submission: {src:#x}+{len:#x}, {differ} bytes, the first at +{first:#x} ({}) (the first 16)",
                        crate::regions::describe(crate::regions::base_of(src))
                    );
                }
            }
        }
        self.kept.clear();
        self.copied.clear();
    }

    /// Whether no fill is held.
    pub(crate) fn is_empty(&self) -> bool {
        self.fills.is_empty() && self.reads.is_empty()
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.fills.reuse();
        self.reads.reuse();
        #[cfg(feature = "diagnostics")]
        {
            self.kept.reuse();
            self.copied.reuse();
        }
    }
}

/// Diagnostics: the report's line, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let c: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Relaxed) as f64).collect();
    let f = |i: usize| c[i] / frames;
    if f(at::DONE) + f(at::LEFT) == 0.0 {
        return;
    }
    let check = format!(
        "; check: {:.0} compared with their source at submission, {:.1} different ({:.0} bytes)",
        f(at::COMPARED),
        f(at::DIFFERENT),
        f(at::DIFFERENT_BYTES)
    );
    tracing::debug!(
        "  fills at a list's close (table constant views; with BEER_PREP_AT_CLOSE also root views, texture copy \
         footprints, upload blocks and rectangles' vertices) per frame: {:.0} done at their list's close ({:.2} MB, {:.2} ms summed over the \
         recording threads, at {:.0} closes); {:.0} left to the submission ({:.2} MB): {:.0} with the source \
         outside the transient pool, {:.0} held for a close that did not come{check}",
        f(at::DONE),
        f(at::DONE_BYTES) / 1e6,
        f(at::DONE_US) / 1e3,
        f(at::CLOSES),
        f(at::LEFT),
        f(at::LEFT_BYTES) / 1e6,
        f(at::LEFT_ELSEWHERE),
        f(at::UNCLOSED),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::StepFrom;

    #[test]
    fn table_fills_by_the_pool_whatever_the_switch() {
        for wanted in [false, true] {
            assert_eq!(rule(StepFrom::FillTable, wanted, || true), Where::Close);
            assert_eq!(rule(StepFrom::FillTable, wanted, || false), Where::Elsewhere);
        }
    }

    #[test]
    fn root_views_and_footprints_only_with_the_switch_and_by_the_pool() {
        for from in [StepFrom::FillRoot, StepFrom::FillFootprint] {
            // Off: the pool is not even asked.
            assert_eq!(rule(from, false, || panic!("asked")), Where::Off);
            assert_eq!(rule(from, true, || true), Where::Close);
            assert_eq!(rule(from, true, || false), Where::Elsewhere);
        }
    }

    #[test]
    fn upload_blocks_are_the_lists_own_memory() {
        assert_eq!(rule(StepFrom::FillUpload, true, || panic!("asked")), Where::Close);
        assert_eq!(rule(StepFrom::FillUpload, false, || panic!("asked")), Where::Off);
    }

    #[test]
    fn title_copies_never() {
        for from in [StepFrom::CopyRegion, StepFrom::CopyResource] {
            for wanted in [false, true] {
                assert_eq!(rule(from, wanted, || true), Where::NotAFill);
            }
        }
    }

    #[test]
    fn host_reads_only_with_the_switch_and_by_the_pool() {
        assert_eq!(read_rule(false, || panic!("asked")), Where::Off);
        assert_eq!(read_rule(true, || true), Where::Close);
        assert_eq!(read_rule(true, || false), Where::Elsewhere);
    }

    #[test]
    fn held_reads_run_once() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};
        let ran = Arc::new(AtomicU32::new(0));
        let mut held = AtClose::default();
        let counter = ran.clone();
        held.reads.push((0, 0, Box::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));
        assert!(!held.is_empty());
        held.run(true);
        assert!(held.is_empty());
        held.run(false);
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn held_fills_copy_their_source_once() {
        let block: Vec<u8> = (0..=255).collect();
        let mut scratch = vec![0u8; 256];
        let mut held = AtClose::default();
        held.fills.push((scratch.as_mut_ptr() as usize + 16, block.as_ptr() as usize + 32, 64, StepFrom::FillUpload));
        held.fills.push((scratch.as_mut_ptr() as usize + 128, block.as_ptr() as usize, 8, StepFrom::FillRoot));
        assert!(!held.is_empty());
        held.run(true);
        assert!(held.is_empty());
        assert_eq!(&scratch[16..80], &block[32..96]);
        assert_eq!(&scratch[128..136], &block[..8]);
        assert!(scratch[..16].iter().chain(&scratch[80..128]).chain(&scratch[136..]).all(|&b| b == 0));
        // Done: a submission's run finds nothing left.
        scratch.fill(0);
        held.run(false);
        assert!(scratch.iter().all(|&b| b == 0));
    }
}
