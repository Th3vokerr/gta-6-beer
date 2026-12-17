//! `BEER_MESH_WARM` (on by default; `=0` turns it off): a mesh pipeline made
//! in play on a pipeline worker is drawn with once, into a list of the
//! worker's own that is closed and never run, so that the driver's compile
//! of it happens on the worker and not at the pipeline's first real draw.
//! The driver compiles a mesh pipeline at its first draw, not at its
//! creation: in a traced heavy scene a frame of 2.9 s and one of 0.8 s were a
//! recording thread inside `DispatchMesh` for a mesh pipeline the game had
//! made in play.
//!
//! Memory: each worker holds one list and one allocator lease for it, given
//! back and taken again at its next warm-up; nothing else is kept.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12GraphicsCommandList6};
use windows::core::Interface;

use crate::pipeline::host::HostPipeline;

/// `BEER_MESH_WARM` unless `=0`, read once.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("BEER_MESH_WARM").is_ok_and(|v| v.trim() == "0");
        tracing::info!(on, "pipelines: mesh pipelines made in play drawn with once on the worker that made them (BEER_MESH_WARM)");
        on
    })
}

thread_local! {
    /// This is a pipeline worker ([`worker_started`]).
    static WORKER: Cell<bool> = const { Cell::new(false) };
    /// The worker's list for [`warm`] and its allocator's lease.
    static LIST: RefCell<Option<(crate::allocators::Lease, ID3D12GraphicsCommandList)>> = const { RefCell::new(None) };
}

/// Mesh pipelines warmed, and their microseconds.
static WARMED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The calling thread is a pipeline worker.
pub(super) fn worker_started() {
    WORKER.set(true);
}

/// `made` was just made; `in_play`: the game is past its menu's hold. A mesh
/// pipeline made in play on a worker is drawn with once (with the switch).
pub(super) fn after_make(made: Option<&HostPipeline>, in_play: bool) {
    if let Some(p) = made
        && p.mesh
        && in_play
        && WORKER.get()
        && on()
    {
        warm(p);
    }
}

/// Records a mesh dispatch with `p` into this worker's own list, closed and never run.
fn warm(p: &HostPipeline) {
    let Some(host) = crate::host::host() else { return };
    let began = Instant::now();
    LIST.with_borrow_mut(|slot| {
        let opened = match slot.take() {
            Some((lease, list)) => {
                drop(lease);
                crate::allocators::open(crate::allocators::DIRECT, &list).map(|lease| (lease, list))
            }
            None => crate::allocators::create(crate::allocators::DIRECT, &host.device),
        };
        let Ok((lease, list)) = opened else { return };
        // SAFETY: an open list of ours that is closed below and never executed; live objects.
        unsafe {
            list.SetGraphicsRootSignature(&p.root);
            list.SetPipelineState(&p.pso);
            if let Ok(l6) = list.cast::<ID3D12GraphicsCommandList6>() {
                l6.DispatchMesh(1, 1, 1);
            }
            let _ = list.Close();
        }
        lease.closed();
        *slot = Some((lease, list));
    });
    let us = began.elapsed().as_micros() as u64;
    let n = WARMED[0].fetch_add(1, Ordering::Relaxed) + 1;
    let total = WARMED[1].fetch_add(us, Ordering::Relaxed) + us;
    if n <= 8 || n.is_power_of_two() {
        tracing::debug!(
            warmed = n,
            ms_so_far = total / 1000,
            this_ms = us / 1000,
            "pipelines: a mesh pipeline made in play drawn with once on its worker (BEER_MESH_WARM)"
        );
    }
}
