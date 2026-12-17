//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

pub mod firstperson;
mod host;
pub mod modules;
pub mod mouselook;
pub mod native_actions;
pub mod population;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod settings;
// Rescues the title's spatial audio setup when the default endpoint refuses
// it, which otherwise leaves the game silent.
pub mod spatial_fallback;
pub mod timecycle;
pub mod vehicle;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use beer_gpu::bvh;
pub use beer_gpu::cardmem;
pub use beer_gpu::cardzones;
pub use beer_gpu::dlss;
pub use beer_gpu::dlssfg;
pub use beer_gpu::rr;
pub use beer_gpu::ffx;
pub use beer_gpu::fsr;
pub use beer_gpu::xess;
pub use beer_gpu::xefg;
pub use beer_gpu::sharpen;
pub use beer_gpu::console;
pub use beer_gpu::copyback;
pub use beer_gpu::descriptor::translate_as_host;
pub use beer_gpu::reflex;
pub use beer_gpu::nvprofile;
pub use modules::xmem::alias_pool_pages;
pub use beer_gpu::title_wc_heap;
pub use beer_gpu::wcdemand;
pub use beer_gpu::descriptor::view_slot_freed;
pub use beer_gpu::descriptor::view_slot_freeing;
pub use beer_gpu::heapfeed;
pub use beer_gpu::mips;
pub use beer_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use beer_gpu::tableslots;
pub use beer_gpu::rootsize;
pub use beer_gpu::pager;
pub use beer_gpu::pieces;
pub use beer_gpu::streamed;
pub use beer_gpu::tablefill;
pub use beer_gpu::texevents;
pub use beer_gpu::fence::wait_on_address;
pub use beer_gpu::list::thin_drain;
pub use beer_gpu::wcheap;

use beer_loader::{ImportResolver, Provenance, Resolution};
use beer_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

/// A return hook found its per-thread stack of saved return addresses
/// empty: where the title's call goes back to is unknown, so the process
/// cannot go on. Says which hook first, in the log and in crashes.log
/// (`std::process::abort` ends with 0xC0000409 and no report of its own),
/// then aborts.
#[cold]
#[inline(never)]
pub(crate) fn abort_lost_return(site: &str) -> ! {
    use std::io::Write as _;
    let thread = std::thread::current();
    tracing::error!(
        site,
        thread = thread.name().unwrap_or("unnamed"),
        "hook: no saved return address on this thread, the process ends (0xC0000409)"
    );
    beer_loader::log_crash(&format!(
        "beer: {site}: no saved return address on thread {:?} ({}), the process ends (0xC0000409)",
        thread.id(),
        thread.name().unwrap_or("unnamed"),
    ));
    let _ = std::io::stderr().flush();
    let _ = std::io::stdout().flush();
    std::process::abort();
}
