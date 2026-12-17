//! The title's views of its physical pages, as the runtime maps them
//! (`beer_hle` xmem: each allocation of physical pages a section, each
//! mapping a view of consecutive pages of it): which title memory views
//! show now ([`shown`], what makes it readable in place), and which other
//! addresses show the same bytes ([`aliases_of_block`],
//! [`aliases_of_range`], for the write guards).
//!
//! Two ways to keep them, chosen once per run: [`plain`] (the default)
//! and, with `BEER_TITLEVIEWS_INDEX=1` (off; A/B), [`indexed`], which
//! keeps a view as one entry instead of one per 64 KiB block and answers
//! [`shown`], asked for every in-place read of title memory, without a
//! lock. A frame reset maps some 28,000 views; the plain map writes every
//! block of each into its index under one lock.

mod indexed;
mod plain;

/// `BEER_TITLEVIEWS_INDEX=1`, read once, at the first view.
fn index_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BEER_TITLEVIEWS_INDEX").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("title views: indexed by section, spans read without a lock (BEER_TITLEVIEWS_INDEX=1)");
        }
        on
    })
}

/// The other addresses (block starts) whose views show the same section
/// bytes as the block at `block` (a block start), if a view holds it.
pub(crate) fn aliases_of_block(block: usize) -> Vec<usize> {
    if index_on() { indexed::aliases_of_block(block) } else { plain::aliases_of_block(block) }
}

/// For each block of `[at, at + len)` (block starts, from the one `at`
/// lies in): the other addresses that show its bytes, as
/// [`aliases_of_block`] gives them, where they are fewer than `fewer_than`
/// (else none). One look at the views for the whole range.
pub(crate) fn aliases_of_range(at: usize, len: usize, fewer_than: usize, each: impl FnMut(usize)) {
    if index_on() {
        indexed::aliases_of_range(at, len, fewer_than, each);
    } else {
        plain::aliases_of_range(at, len, fewer_than, each);
    }
}

/// The runtime mapped `[at, at + len)` as a view of `section` from
/// `offset` on. Call after [`crate::title_memory_remapped`] of the range.
pub fn title_memory_view(at: usize, len: usize, section: usize, offset: u64) {
    if index_on() {
        indexed::title_memory_view(at, len, section, offset);
    } else {
        plain::title_memory_view(at, len, section, offset);
    }
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
pub(crate) fn views_gone(at: usize, len: usize) {
    if index_on() { indexed::views_gone(at, len) } else { plain::views_gone(at, len) }
}

/// Whether views the runtime mapped show every byte of `[at, at + len)`
/// now (`crate::safecopy::read`: what makes a step's source readable
/// in place). Holds only while the caller excludes changes of the mapping
/// over the range (`crate::watch::title_memory_reading_now`).
pub(crate) fn shown(at: usize, len: usize) -> bool {
    if index_on() { indexed::shown(at, len) } else { plain::shown(at, len) }
}
