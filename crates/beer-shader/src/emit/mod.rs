//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod abi;
mod alike;
mod bitcode;
/// The wave-wide retry of SCC joined behind a per-lane skip, by thread-group size.
#[cfg(test)]
mod widen_tests;
/// Lane pairs for split console waves with a divergent loop barrier or racing LDS counters.
#[cfg(test)]
mod buffer_tests;
pub(crate) mod by_hash;
pub use by_hash::{code_key, rules_for};
pub mod sites;
mod container;
mod counted;
mod earlydepth;
mod f16native;
#[cfg(feature = "host")]
pub mod host;
mod interphigh;
mod lower;
mod made;
mod meshexact;
mod own_bits;
mod postfx;
pub use postfx::{Strips, postfx_strips_for, with_postfx_strips};
mod rect;
mod sampler;
mod shader;
mod threading;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use sampler::StaticSampler;
pub use lower::{host_float_bits, host_max_wave, host_uses_wave32, set_host_max_wave, host_nvidia, set_host_nvidia};
pub use lower::{direct_bindings, promote_bindings_enabled, root_budget_guard, with_direct_bindings, with_promote_cbvs_disabled};
pub use rect::rect_list_gs;
pub use earlydepth::force_early_depth;
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MEMORY_FAULTS, MEMORY_PAGES, PROMOTED_CBV_BASE, PROMOTED_SRV_BASE,
    PROMOTED_TABLE_SRV_SPACE, SHIFT_PACK_SHIFT, TABLE_SLOT_MASK, USER_PROMOTED_SRV_SHIFTS, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SHIFT_STRUCTURE, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_STRIDES_COUNT, SLOT_TABLES, USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_ZERO,
    USER_VIEW_ADDRESS, USER_VIEW_BIAS, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS, heap_view_slot, set_view_heap_limit, set_view_title_limit, view_heap_limit, view_title_limit,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};
pub use meshexact::{MeshExact, mesh_exact, mesh_exact_setting, summary as mesh_exact_summary};
pub use f16native::{
    F16Native, f16_native, f16_native_live, f16_native_setting,
    program_lines as f16_native_programs, summary as f16_native_summary,
};
pub use interphigh::{
    InterpHigh, interp_high_half, interp_high_half_setting, summary as interp_high_half_summary,
};
pub use shader::{MESH_REPORT_BUCKETS, MESH_REPORT_DWORDS, mesh_report_cell, mesh_report_slot};

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `BEER_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`beer-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("BEER_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `BEER_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`beer-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("BEER_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

/// Use the host's float multiply for the legacy multiply family.
const FAST_MUL_LEGACY: u32 = 256;

/// On by default ("Fast shader math" in the launcher): the host's plain multiply for
/// every legacy multiply, the programs that classify floats included (where it is not
/// the console's result for `0 × inf` and `0 × NaN`). `BEER_SHADER_OPT=16383` runs the
/// exact translation instead (without this and [`ONE_MEETING`]).
pub(crate) const PLAIN_MUL: u32 = 32768;

/// Enable LLVM/DXIL fast-math flags (`fast`) on f32 arithmetic and lower
/// f32/f16 max/min, med3, fract, f32-to-f16, and mad/mac to direct hardware
/// DXIL intrinsics instead of multi-instruction NaN/signed-zero/software
/// emulations.
pub(crate) const FAST_FP: u32 = 512;

/// A console wave64 program run as two host waves of 32: its exchanges through LDS take two
/// sets of dwords in turn, and the second meeting of an exchange (which keeps its dwords from
/// being written again before both waves read them) is left out wherever every path from it
/// to the next store into the same set meets the group first (`Module::drop_second_meetings`).
pub(crate) const ONE_MEETING: u32 = 16384;

/// The second meetings of exchanges the translations of this run made, and those left out
/// ([`ONE_MEETING`]).
static ONE_MEETING_COUNTS: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

pub(crate) fn one_meeting_noted(made: usize, left_out: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    ONE_MEETING_COUNTS[0].fetch_add(made as u64, Relaxed);
    ONE_MEETING_COUNTS[1].fetch_add(left_out as u64, Relaxed);
}

/// The second meetings of exchanges this run's translations made, and those left out.
pub fn one_meeting_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (ONE_MEETING_COUNTS[0].load(Relaxed), ONE_MEETING_COUNTS[1].load(Relaxed))
}

/// The legacy multiply guards this run's translations met, those dropped whole and those
/// left one compare of (`bitcode::opt::RANGES`).
pub fn legacy_guard_counts() -> (u64, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let c = &bitcode::opt::LEGACY_GUARDS;
    (c[0].load(Relaxed), c[1].load(Relaxed), c[2].load(Relaxed))
}

/// The programs `bitcode::opt::DATA_FINITE` was asked for and left to the ranges alone,
/// for testing what they read for an infinity or a NaN.
pub fn data_finite_refusals() -> u64 {
    bitcode::opt::LEGACY_GUARDS[3].load(std::sync::atomic::Ordering::Relaxed)
}

/// The legacy multiply guards that kept a compare only because something in the program
/// tells the sign of the zero the product alone would give.
pub fn legacy_guards_kept_for_sign() -> u64 {
    bitcode::opt::LEGACY_GUARDS[4].load(std::sync::atomic::Ordering::Relaxed)
}

/// The lowering and clean-up passes that run before DXIL is written.
/// `BEER_SHADER_OPT`:
/// - unset: every pass.
/// - `0`: disable all optional passes.
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///   128 unsigned address bounds and integer cast chains.
///   256 host float multiplication for legacy instructions, including its
///   usual signed-zero and NaN/Inf behavior.
///   512 fast-math flags on f32 binary ops (`fast`), hardware `legacyF32ToF16`,
///   direct `FMax`/`FMin`/`Frac`/`FMad`/`Saturate`, and f32 algebraic folding.
///   1024 native float classification and folds for lane counts, uniform
///   broadcasts, quad differences, float joins, and (with 512) f16 round trips.
///   2048 eliminate per-lane register selects where all uses share a guard,
///   and reuse dominating values exposed by late rewrites.
///   4096 coalescing contiguous raw SRV loads (`WIDE`) and Wave32 cooperative
///   interval scan loop rewriting.
///   8192 raw SRV load reuse across write-free dominated blocks (`DOM_LOADS`).
///   16384 one meeting per exchange of two host waves where the next store into its
///   dwords is behind another meeting (`ONE_MEETING`).
///   32768 the host's plain multiply for every legacy multiply (`PLAIN_MUL`).
///   65536 only when asked for by number ([`OPT_IN`]): a legacy multiply's guard
///   without the compares that the spans of its factors show cannot matter (`RANGES`).
///   131072 not part of "every pass": those spans with what a program reads taken
///   as finite (`DATA_FINITE`).
///
/// Part of the translation: the shader cache keys on it (`beer-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    static PASSES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PASSES.get_or_init(|| parse_shader_opt(std::env::var("BEER_SHADER_OPT").ok().as_deref()))
}

/// The passes that run only when `BEER_SHADER_OPT` names them (131071 is every pass
/// with it): what `RANGES` gained in play was within what two runs of one build
/// differ by (the bench spot, 31.4 against 32.3 frames a second at like draw counts;
/// the ceiling of every legacy guard dropped, unsound, was 4%, and the sound pass
/// takes 18% of the zero tests).
pub(crate) const OPT_IN: u32 = bitcode::opt::RANGES;

/// The passes when `BEER_SHADER_OPT` is unset or unreadable: every pass but
/// [`OPT_IN`]'s, with [`PLAIN_MUL`] (65535, the setup the release is measured with).
pub(crate) const DEFAULT_PASSES: u32 =
    ((bitcode::opt::ALL | FAST_MUL_LEGACY | FAST_FP | ONE_MEETING) & !OPT_IN) | PLAIN_MUL;

/// `BEER_SHADER_OPT`'s value; [`DEFAULT_PASSES`] when it is unset or unreadable.
fn parse_shader_opt(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    let all = bitcode::opt::ALL | FAST_MUL_LEGACY | FAST_FP | ONE_MEETING;
    parsed.map_or(DEFAULT_PASSES, |n| n & (all | PLAIN_MUL | bitcode::opt::DATA_FINITE))
}

#[cfg(test)]
#[test]
fn the_passes_with_no_measured_gain_run_only_when_asked_for() {
    assert_eq!(parse_shader_opt(None) & OPT_IN, 0);
    assert_eq!(parse_shader_opt(Some("invalid")) & OPT_IN, 0);
    // Every pass, with it.
    assert_eq!(parse_shader_opt(Some("131071")) & OPT_IN, OPT_IN);
    assert_eq!(parse_shader_opt(Some("131071")), parse_shader_opt(None) | OPT_IN);
    // And what a program reads taken as finite, with them.
    assert_ne!(parse_shader_opt(Some("229375")) & bitcode::opt::DATA_FINITE, 0);
}

#[cfg(test)]
#[test]
fn the_default_is_the_measured_setup_and_16383_the_exact_one() {
    assert_eq!(parse_shader_opt(None), 65535);
    assert_eq!(parse_shader_opt(Some("65535")), parse_shader_opt(None));
    let exact = parse_shader_opt(Some("16383"));
    assert_eq!(exact & (PLAIN_MUL | ONE_MEETING | OPT_IN), 0);
    assert_eq!(exact | PLAIN_MUL | ONE_MEETING, parse_shader_opt(None));
}

#[cfg(test)]
#[test]
fn fast_legacy_mul_is_on_by_default_and_can_be_disabled() {
    assert_ne!(parse_shader_opt(None) & FAST_MUL_LEGACY, 0);
    assert_ne!(parse_shader_opt(Some("invalid")) & FAST_MUL_LEGACY, 0);
    assert_eq!(parse_shader_opt(Some("0x100")), FAST_MUL_LEGACY);
    assert_eq!(parse_shader_opt(Some("256")), FAST_MUL_LEGACY);
    assert_eq!(parse_shader_opt(Some("0")), 0);
    assert_eq!(parse_shader_opt(Some("255")) & FAST_MUL_LEGACY, 0);
}

#[cfg(test)]
#[test]
fn fast_fp_is_on_by_default_and_can_be_disabled() {
    assert_ne!(parse_shader_opt(None) & FAST_FP, 0);
    assert_ne!(parse_shader_opt(Some("invalid")) & FAST_FP, 0);
    assert_eq!(parse_shader_opt(Some("0x200")), FAST_FP);
    assert_eq!(parse_shader_opt(Some("512")), FAST_FP);
    assert_eq!(parse_shader_opt(Some("0")), 0);
    assert_eq!(parse_shader_opt(Some("511")) & FAST_FP, 0);
}

/// `BEER_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// A switch that is on unless set to `0` or `off` (spaces around the value ignored: `cmd`'s
/// `set X=0 && ...` keeps the space before `&&`).
fn on_unless_off(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// The value of switch `name`, read once per name by the caller's `OnceLock`.
fn switch_value(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[cfg(test)]
thread_local! {
    /// For tests on this thread: the translator switches below as if set (`Some`), whatever
    /// the environment says. Index by [`Level2`].
    pub(crate) static TEST_LEVEL2: std::cell::Cell<[Option<bool>; 6]> =
        const { std::cell::Cell::new([None; 6]) };
}

/// The translator switches of one batch, for [`level2`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level2 {
    /// `BEER_RCP_ROUNDED`.
    RcpRounded = 0,
    /// `BEER_FMA_SPLIT`.
    FmaSplit = 1,
    /// `BEER_LDS_ONE_HALF`.
    LdsOneHalf = 2,
    /// `BEER_EXCHANGE_PAIRS`.
    ExchangePairs = 3,
    /// `BEER_SMEM_GROUPS`.
    SmemGroups = 4,
    /// `BEER_FLOAT_ATOMIC_RUNS`.
    FloatAtomicRuns = 5,
}

/// Whether one of the batch's switches is on (each read once; all on unless `=0`, but
/// `BEER_FMA_SPLIT`, which is off unless set: [`fma_split`]).
pub(crate) fn level2(which: Level2) -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LEVEL2.with(|t| t.get()[which as usize]) {
        return on;
    }
    static ON: [std::sync::OnceLock<bool>; 6] = [const { std::sync::OnceLock::new() }; 6];
    *ON[which as usize].get_or_init(|| match which {
        Level2::FmaSplit => fma_split() != FmaSplit::Off,
        _ => on_unless_off(switch_value(level2_name(which)).as_deref()),
    })
}

/// The name of one of the batch's switches.
fn level2_name(which: Level2) -> &'static str {
    match which {
        Level2::RcpRounded => "BEER_RCP_ROUNDED",
        Level2::FmaSplit => "BEER_FMA_SPLIT",
        Level2::LdsOneHalf => "BEER_LDS_ONE_HALF",
        Level2::ExchangePairs => "BEER_EXCHANGE_PAIRS",
        Level2::SmemGroups => "BEER_SMEM_GROUPS",
        Level2::FloatAtomicRuns => "BEER_FLOAT_ATOMIC_RUNS",
    }
}

/// `BEER_FMA_SPLIT` ("Fast shader math" only: without [`FAST_FP`] nothing is fused anyway).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FmaSplit {
    /// Unset or `0`: Fast shader math fuses a multiply and the add after it where it may.
    Off,
    /// `1`: the console's multiply-adds that it rounds twice (`v_mad_f32`, `v_mac_f32`) stay a
    /// multiply and an add, without fast-math flags, so neither we nor the driver fuse them.
    Unfused,
    /// `all`: also the console's fused ones (`v_fma_f32`, `v_fmac_f32`), as a multiply and an
    /// add (two roundings where the console makes one).
    All,
}

fn parse_fma_split(value: Option<&str>) -> FmaSplit {
    match value.map(str::trim) {
        Some("1" | "on") => FmaSplit::Unfused,
        Some(v) if v.eq_ignore_ascii_case("all") => FmaSplit::All,
        _ => FmaSplit::Off,
    }
}

/// `BEER_FMA_SPLIT`'s mode, read once.
pub(crate) fn fma_split() -> FmaSplit {
    #[cfg(test)]
    if let Some(on) = TEST_LEVEL2.with(|t| t.get()[Level2::FmaSplit as usize]) {
        return if on { FmaSplit::Unfused } else { FmaSplit::Off };
    }
    static MODE: std::sync::OnceLock<FmaSplit> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_fma_split(switch_value("BEER_FMA_SPLIT").as_deref()))
}

/// `BEER_SKIP_IDLE_WAVES`: costly work only one side of a choice per lane uses runs in a
/// branch of its own, which a wave none of whose lanes wants it skips
/// (`bitcode::opt::guarded`). Off by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdleWaves {
    /// Unset or `0`.
    Off,
    /// `1`: compute programs.
    Compute,
    /// `all`: compute programs, and pixel programs where the choice is the same in all the
    /// wave's lanes.
    All,
}

fn parse_idle_waves(value: Option<&str>) -> IdleWaves {
    match value.map(str::trim) {
        Some("1") => IdleWaves::Compute,
        Some(v) if v.eq_ignore_ascii_case("on") => IdleWaves::Compute,
        Some(v) if v.eq_ignore_ascii_case("all") => IdleWaves::All,
        _ => IdleWaves::Off,
    }
}

/// `BEER_SKIP_IDLE_WAVES`'s mode, read once.
pub(crate) fn idle_waves() -> IdleWaves {
    static MODE: std::sync::OnceLock<IdleWaves> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_idle_waves(switch_value("BEER_SKIP_IDLE_WAVES").as_deref()))
}

/// `BEER_PAIRED_SHADOWS=1`: the tiled sun shadows CS_ShadowRenderTiledCascadesAlphaCB and
/// CS_ShadowRenderTiledCascadesCB, and the constant-cost local shadows' tile classifier, as
/// lane pairs on hosts of 32-lane waves (two console lanes to a host thread: the console's
/// wave as it is), and the scalar parking that cannot keep its pairs moves them one by one
/// (`ir::unspill`). Off by default.
pub(crate) fn paired_shadows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_if_set(switch_value("BEER_PAIRED_SHADOWS").as_deref()))
}

/// `BEER_PAIRED_ALPHA_CASCADES=1`: CS_ShadowRenderTiledCascadesAlphaCB alone as lane pairs, on
/// NVIDIA's hosts only, so both halves of a console wave choose its filter together. Off by
/// default.
pub(crate) fn paired_alpha_cascades() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on_if_set(switch_value("BEER_PAIRED_ALPHA_CASCADES").as_deref()))
}

/// A switch that is off unless set to `1` or `on` (spaces around the value ignored).
fn on_if_set(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"))
}

/// One line for each of the batch's switches set away from its default, for the host's log
/// (`beer-gpu`'s `shader_cache` says each once).
pub fn switch_notes() -> Vec<String> {
    let mut notes = Vec::new();
    for which in [
        Level2::RcpRounded,
        Level2::LdsOneHalf,
        Level2::ExchangePairs,
        Level2::SmemGroups,
        Level2::FloatAtomicRuns,
    ] {
        if !level2(which) {
            notes.push(format!("{}=0: that translator change is off", level2_name(which)));
        }
    }
    if paired_shadows() {
        notes.push("BEER_PAIRED_SHADOWS=1: the tiled sun shadows and the local shadow classifier run as lane pairs".into());
    }
    if paired_alpha_cascades() {
        notes.push("BEER_PAIRED_ALPHA_CASCADES=1: the alpha-tested sun shadow tiles run as lane pairs on NVIDIA".into());
    }
    match idle_waves() {
        IdleWaves::Off => {}
        IdleWaves::Compute => notes.push(
            "BEER_SKIP_IDLE_WAVES=1: compute programs skip costly work no lane of a wave wants".into(),
        ),
        IdleWaves::All => notes.push(
            "BEER_SKIP_IDLE_WAVES=all: compute and pixel programs skip costly work no lane of a wave wants".into(),
        ),
    }
    if direct_bindings() {
        notes.push(
            "BEER_DIRECT_BINDINGS=1: table bindings read at fixed places are bound directly in the root signature".into(),
        );
    }
    match fma_split() {
        FmaSplit::Off => {}
        FmaSplit::Unfused => notes.push(
            "BEER_FMA_SPLIT=1: the console's unfused multiply-adds stay a multiply and an add under Fast shader math"
                .into(),
        ),
        FmaSplit::All => notes.push(
            "BEER_FMA_SPLIT=all: every f32 multiply-add is a multiply and an add, the fused ones too".into(),
        ),
    }
    notes
}

#[cfg(test)]
#[test]
fn level2_switches_are_on_unless_off_and_the_fma_split_off_unless_asked_for() {
    assert!(on_unless_off(None));
    assert!(on_unless_off(Some("1")));
    assert!(on_unless_off(Some("")));
    assert!(!on_unless_off(Some("0")));
    assert!(!on_unless_off(Some("0 ")));
    assert!(!on_unless_off(Some(" OFF")));
    assert_eq!(parse_fma_split(None), FmaSplit::Off);
    assert_eq!(parse_fma_split(Some("0")), FmaSplit::Off);
    assert_eq!(parse_fma_split(Some("1 ")), FmaSplit::Unfused);
    assert_eq!(parse_fma_split(Some("All")), FmaSplit::All);
    assert_eq!(parse_fma_split(Some("2")), FmaSplit::Off);
    assert_eq!(parse_idle_waves(None), IdleWaves::Off);
    assert!(!on_if_set(None));
    assert!(!on_if_set(Some("0")));
    assert!(on_if_set(Some(" 1")));
    assert!(on_if_set(Some("ON")));
    assert_eq!(parse_idle_waves(Some("0")), IdleWaves::Off);
    assert_eq!(parse_idle_waves(Some("1 ")), IdleWaves::Compute);
    assert_eq!(parse_idle_waves(Some("ALL")), IdleWaves::All);
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), reads or writes the view through a handle that
    /// is no raw shader view's, or (for the programs
    /// `by_hash::BOUNDED_SCALAR_READS` names) needs its bounds for a scalar
    /// buffer read at an offset the code computes. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// The bindings taken out of the tables and bound directly
    /// (`BEER_DIRECT_BINDINGS`); empty without that switch.
    pub promoted: Promoted,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

/// What a stage binds directly instead of through its tables
/// (`BEER_DIRECT_BINDINGS`): a root view or a one-descriptor table in place
/// of a table entry the code reads at a fixed place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Promoted {
    /// Table constant views bound as root constant views (`b<reg>` in
    /// [`ROOT_CBV_SPACE`], from [`PROMOTED_CBV_BASE`]): `(reg, table root
    /// parameter, table entry)`.
    pub cbvs: Vec<(u8, u8, u32)>,
    /// Read-only raw table buffers read at fixed offsets, bound as root views
    /// (`t<reg>` in [`ROOT_CBV_SPACE`], from [`PROMOTED_SRV_BASE`]):
    /// `(reg, table root parameter, table entry, most bytes read)`.
    pub srvs: Vec<(u8, u8, u32, u32)>,
    /// Read-only table views bound as one-descriptor tables (`t<reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`]): `(reg, table root parameter, table
    /// entry, DXIL shape)`, the shape `1,2,4,5,6,7,10,11` with bit `0x80` for
    /// a view of unsigned integers.
    pub table_srvs: Vec<(u8, u8, u32, u8)>,
    /// How many of [`Self::table_srvs`], counted from its end, share one
    /// descriptor table (a bundle, `BEER_BUNDLE_TABLE_SRVS`).
    pub bundle: u8,
    /// Sampler tables bound as descriptor tables (`s<reg>..` in
    /// [`PROMOTED_TABLE_SRV_SPACE`]): `(first reg, table root parameter
    /// (`u8::MAX`: the sampler heap), first entry, count)`.
    pub samplers: Vec<(u8, u8, u32, u8)>,
    /// Table unordered views bound as descriptor tables (`u<reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`]), as [`Self::table_srvs`].
    pub table_uavs: Vec<(u8, u8, u32, u8)>,
    /// How many raw table SRVs come before the raw table UAVs in the shifts
    /// dword ([`USER_PROMOTED_SRV_SHIFTS`]).
    pub raw_uav_shift_base: u8,
    /// [`SLOT_TABLES`] words carry `shift >> 2` in bits 28..29
    /// ([`SHIFT_PACK_SHIFT`]).
    pub packed_shifts: bool,
}

impl Promoted {
    /// Whether any binding of the stage was taken out of its tables.
    pub fn any(&self) -> bool {
        !(self.cbvs.is_empty()
            && self.srvs.is_empty()
            && self.table_srvs.is_empty()
            && self.samplers.is_empty()
            && self.table_uavs.is_empty())
    }

    /// The entries of [`Self::table_srvs`] that have a descriptor table
    /// each, and those of the bundle ([`Self::bundle`]).
    pub fn table_srv_split(&self) -> (&[(u8, u8, u32, u8)], &[(u8, u8, u32, u8)]) {
        let n = self.table_srvs.len();
        let bundled = bundle_len(n, self.bundle);
        self.table_srvs.split_at(n - bundled)
    }

    /// The bundle's range: its first register and its descriptor count.
    pub fn bundle_range(&self) -> Option<(u8, u8)> {
        let (_, bundled) = self.table_srv_split();
        let (first, last) = (bundled.first()?.0, bundled.last()?.0);
        Some((first, last.checked_sub(first)?.checked_add(1)?))
    }

    /// The descriptor tables these take, a dword each.
    pub fn tables(&self) -> u32 {
        promoted_tables_of(self.table_srvs.len(), self.bundle, self.samplers.len(), self.table_uavs.len())
    }
}

/// The most dwords a D3D12 root signature holds.
pub const ROOT_SIGNATURE_DWORDS: u32 = 64;

/// The most root-signature dwords one stage's parameters may take while it
/// binds directly (`BEER_ROOT_BUDGET_GUARD`): a compute pipeline has the
/// whole signature, a graphics pipeline shares it between its stages.
pub fn stage_root_cap(stage: HwStage) -> u32 {
    match stage {
        HwStage::Cs => ROOT_SIGNATURE_DWORDS,
        HwStage::Ps => 36,
        _ => 28,
    }
}

/// The root-signature dwords of one stage's parameters as `beer-gpu`
/// declares them: root constants, two per root view, one per
/// one-view table (the table lists and the title's root UAVs below 64).
pub fn root_dwords_of(user_dwords: u32, root_cbvs: &[u8], root_srvs: &[u8], root_uavs: &[u8], tables: u32) -> u32 {
    let srvs: u32 = root_srvs.iter().map(|&s| if s == SLOT_TABLES { 1 } else { 2 }).sum();
    let uavs: u32 = root_uavs.iter().map(|&s| if s < 64 { 1 } else { 2 }).sum();
    user_dwords + 2 * root_cbvs.len() as u32 + srvs + uavs + tables
}

/// How many of `n` directly bound table SRVs a bundle of `bundle` holds
/// (none for fewer than two).
pub fn bundle_len(n: usize, bundle: u8) -> usize {
    let b = usize::from(bundle).min(n);
    if b >= 2 { b } else { 0 }
}

/// The descriptor tables the direct bindings take, a dword each.
pub fn promoted_tables_of(table_srvs: usize, bundle: u8, samplers: usize, table_uavs: usize) -> u32 {
    let bundled = bundle_len(table_srvs, bundle);
    (table_srvs - bundled + usize::from(bundled != 0) + samplers + usize::from(table_uavs != 0)) as u32
}

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }

    /// The root-signature dwords this stage's parameters take ([`root_dwords_of`]).
    pub fn root_dwords(&self) -> u32 {
        root_dwords_of(self.user_data_dwords(), &self.root_cbvs, &self.root_srvs, &self.root_uavs, self.promoted.tables())
    }
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = beer_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let mut native = translated_program(&c)?;
    // The PostFX effects [`with_postfx_strips`] leaves out, in the console code before anything
    // reads it: every form and retry below starts from this program (as upstream's
    // `translate_plain`).
    postfx::apply(&mut native);
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&c, &native, &p) {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

/// A generic input of a pixel program (one without a system value) as a pipeline links
/// it to the stage before: its semantic and the components the program's code reads
/// ([`pixel_reads`], [`translate_trimmed`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Read {
    pub name: String,
    pub index: u32,
    /// Components read, bit 0 for x.
    pub mask: u8,
}

/// The generic inputs a translated pixel program reads, from its host code's `ISG1` (the
/// components each reads, as the translation marked them); none for code that does not
/// parse.
pub fn pixel_reads(dxil: &[u8]) -> Option<Vec<Read>> {
    use crate::dxbc::u32_at;
    let c = Container::parse(dxil).ok()?;
    let Some(part) = c.part(FourCC::ISG1) else {
        return Some(Vec::new());
    };
    let part = part.data;
    let (count, base) = (u32_at(part, 0).ok()? as usize, u32_at(part, 4).ok()? as usize);
    let mut reads = Vec::new();
    for i in 0..count {
        let at = base.checked_add(32usize.checked_mul(i)?)?;
        let name_at = u32_at(part, at + 4).ok()? as usize;
        let name = part.get(name_at..)?.split(|&b| b == 0).next()?;
        let (mask, rw) = (*part.get(at + 24)?, *part.get(at + 25)?);
        if u32_at(part, at + 12).ok()? == 0 && mask & rw != 0 {
            reads.push(Read {
                name: String::from_utf8_lossy(name).into_owned(),
                index: u32_at(part, at + 8).ok()?,
                mask: mask & rw,
            });
        }
    }
    Some(reads)
}

/// Whether a translated mesh program's outputs are over D3D12's 32 KiB as the validator
/// measures them ([`container::mesh_output_bytes`]: its vertex and primitive elements and
/// the maxima its `PSV0` declares). False for code of other stages, or that does not parse.
/// D3D12 lets drivers refuse such a program; the console's own pedestrian decal, fire and
/// spatter programs are over it (66 to 71 vertex components at 128 vertices).
pub fn mesh_outputs_over_limit(dxil: &[u8]) -> bool {
    let over = || -> Option<bool> {
        let c = Container::parse(dxil).ok()?;
        let psv = c.part(FourCC::PSV0)?.data;
        // PSV0: its runtime info's size, then the info; the stage at 24 (13 mesh), the
        // maxima at 12 and 14.
        if *psv.get(4 + 24)? != 13 {
            return Some(false);
        }
        let half = |at: usize| psv.get(4 + at..6 + at).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
        let (max_vertices, max_primitives) = (half(12)?, half(14)?);
        let sig = |fourcc| c.part(fourcc).map_or(Some(Vec::new()), |p| signature(p.data).ok());
        let (vertex, primitive) = (sig(FourCC::OSG1)?, sig(FourCC::PSG1)?);
        Some(
            container::mesh_output_bytes(&vertex, &primitive, max_vertices, max_primitives)
                > container::MESH_OUTPUT_LIMIT,
        )
    };
    over().unwrap_or(false)
}

/// [`translate`] (with `quad_masked`, [`translate_quad_masked`]) of a mesh or pixel program
/// for a pipeline whose pixel program reads `reads` ([`pixel_reads`] of its translation):
/// a mesh program's generic vertex outputs and a pixel program's generic inputs are cut
/// to the components `reads` names, from the first read to the last; elements of which
/// none is read are left out ([`container::cut_to_reads`]). The two programs of a
/// pipeline then declare the same, and a mesh program over D3D12's 32 KiB of outputs
/// ([`mesh_outputs_over_limit`]) comes under it when its pixel program reads less than
/// it writes (the title's do: 45 to 60 components of the 64 that fit). Nothing a pixel
/// program reads changes, nor what it is given. Programs of other stages translate as by
/// [`translate`].
pub fn translate_trimmed(container: &[u8], reads: &[Read], quad_masked: bool) -> Result<HostShader, ShaderError> {
    lower::with_reads(reads, || {
        if quad_masked {
            translate_quad_masked(container)
        } else {
            translate(container)
        }
    })
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        lds_meetings: [0; 2],
        promoted: Promoted::default(),
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    match translate_structured(c, native, p) {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = beer_tracy::zone!("shader: emit");
    // `BEER_INTERP_HIGH_HALF` (report or 1): the program's f16 interpolations counted once.
    if interphigh::interp_high_half() != interphigh::InterpHigh::Off {
        interphigh::scan(by_hash::hash(c), native.stage, p);
    }
    // `BEER_F16_NATIVE` (report or 1): the narrowings of the form that stands, counted once.
    f16native::begin();
    let gone = by_hash::stripped_gone(c);
    let loops_open = by_hash::loops_open(c);
    let r = ir::with_gone(gone, || {
        ir::with_loops_open(loops_open, || match emit_forms(c, native, p, st, io, res) {
            // A descriptor only measured: once more with eight-dword loads taken for 2D
            // images ([`lower::with_measured_descriptors`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        })
    });
    if f16native::f16_native() != f16native::F16Native::Off
        && let Ok(shader) = &r
    {
        f16native::settle(by_hash::hash(c), native.stage, &shader.dxil);
    }
    r
}

/// [`emit`]: the forms tried.
fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(by_hash::rules(c));
    let hash = by_hash::hash(c);
    let _hash = by_hash::enter_hash(hash);
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let chosen = choose_form(c, native, p, st, io, res)?;
    // Only the winning attempt matters. For instance, 2cc4c197ee29e291
    // discards an earlier attempt with a divergent barrier.
    let need_pairs = chosen.loop_barriers || chosen.split_lds_atomics;
    let paired = need_pairs.then(|| lane_pairs(c, native, p));
    let hazard = if chosen.loop_barriers {
        "a group barrier in a loop each lane leaves on its own"
    } else {
        "multiple returning LDS counter atomics"
    };
    paired_or_refused_for(Ok(chosen.shader), paired, hash, lower::host_max_wave() == 32, hazard)
}

/// Keep the pairing decisions attached to their form through widening and retries.
/// They need not be serialized or carried across translations on a worker.
struct Form {
    shader: HostShader,
    loop_barriers: bool,
    split_lds_atomics: bool,
}

impl Form {
    fn resolved(shader: HostShader) -> Self {
        Self {
            shader,
            loop_barriers: false,
            split_lds_atomics: false,
        }
    }
}

fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
}

/// Never use a known unsafe split form on a 32-lane host. Preserve the existing fallback on a 64-lane host trying its 32-lane retry.
#[cfg(test)]
fn paired_or_refused(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
) -> Result<HostShader, ShaderError> {
    paired_or_refused_for(
        chosen,
        paired,
        hash,
        host_wave32,
        "a group barrier in a loop each lane leaves on its own",
    )
}

fn paired_or_refused_for(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
    hazard: &str,
) -> Result<HostShader, ShaderError> {
    let why = match paired {
        None => return chosen,
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok(shader),
        Some(_) if !host_wave32 => return chosen,
        Some(Err(e @ ShaderError::Unsupported { what: lower::ONLY_DATA, .. })) => return Err(e),
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(ShaderError::Unsupported { what, .. })) => what.to_owned(),
        Some(Err(e)) => e.to_string(),
    };
    Err(ShaderError::Unsupported {
        offset: 0,
        what: kept_text(format!(
            "program {hash:016x}: {hazard}, in a group of one \
             console wave run as two 32-lane host waves; lane pairs refused: {why}"
        )),
    })
}

/// `text` as the `&'static str` a [`ShaderError`] holds: each distinct text is allocated once
/// and kept for the life of the process (one per program [`paired_or_refused`] refuses).
fn kept_text(text: String) -> &'static str {
    static KEPT: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&known) = kept.get(text.as_str()) {
        return known;
    }
    let new: &'static str = Box::leak(text.into_boxed_str());
    kept.insert(new);
    new
}

/// A descriptor used only as data is the one refusal that `emit` retries with
/// measured descriptors. Preserve its original location across unsuccessful forms.
fn lane_pair_data_refusal(
    paired: &Result<(HostShader, Option<u32>), ShaderError>,
) -> Option<(usize, &'static str)> {
    match paired {
        Err(ShaderError::Unsupported { offset, what }) if *what == lower::ONLY_DATA => Some((*offset, *what)),
        _ => None,
    }
}

fn settled<T>(r: Result<T, ShaderError>, paired_err: Option<(usize, &'static str)>) -> Result<T, ShaderError> {
    match (r, paired_err) {
        (Err(ShaderError::Unsupported { .. }), Some((offset, what))) => Err(ShaderError::Unsupported { offset, what }),
        (r, _) => r,
    }
}

fn choose_form(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<Form, ShaderError> {
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(p, st).is_ok()
    {
        let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(shader, _)| shader);
        }
    }
    let original = emit_program(c, native, p, st, io, res);
    let original_needs = lower::take_needs();
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    let mut paired_err = None;
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let done = |r: &Result<(Form, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p);
            if matches!(&paired, Ok((_, wave)) if *wave != Some(64)) {
                return paired.map(|(shader, _)| Form::resolved(shader));
            }
            paired_err = lane_pair_data_refusal(&paired);
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err(_) => false,
        };
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let form = |p: Option<ir::Program>| {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let again = widen(c, native, p, false);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(c, native, p, false));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        let forms = [form(ir::without_early_outs(p)), form(ir::without_skips(p, false))];
        for f in &forms {
            if let Some((p, st, io, res)) = f {
                let again = emit_program(c, native, p, st, io, res);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                let deep = form(ir::without_skips(p, true));
                if let Some((p, st, io, res)) = &deep {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(c, native, p, true));
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            for f in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for f in &forms {
                if let Some((p, st, io, res)) = f {
                    let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                return local.map(|(shader, _)| shader);
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (`ptfx_CS_lightAtlas_Sprite` and `_Trail`); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails, E_INVALIDARG on an RTX 5070), so it never runs either
        // way. On an RTX 5070 this brings `CS_Tiling_Generate_Opaque` and `CS_Visibility` to
        // 32 lanes.
        let deep = form(ir::without_skips(p, true));
        let bases = [
            deep.as_ref().map(|f| &f.0),
            forms[1].as_ref().map(|f| &f.0),
            forms[0].as_ref().map(|f| &f.0),
            Some(p),
        ];
        if let Some(base) = bases.into_iter().flatten().next() {
            let again = widen(c, native, base, false);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        if matches!(&original, Ok((_, Some(64)))) {
            if ir::stall_guard_off() {
                ir::note_still_wide();
            } else {
                // Decide on lane pairing once, after selecting the winning retry.
                // Otherwise a refused pairing here can be hidden by the original
                // wave64 form, even when the refusal would trigger a descriptor retry.
                let (again, wide) = ir::without_stall_guard(|| {
                    lower::take_needs();
                    lower::take_live_quads();
                    choose_form(c, native, p, st, io, res)
                });
                if again.is_ok() && !wide {
                    return again;
                }
            }
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs), or a scalar descriptor joined there (`lower::Lower::split_join`): right
    // once the wave takes that skip together ([`widen_seeded`]; the lowering has named the
    // skipped blocks).
    let mut deferred_split_joins = false;
    let original = match original {
        Err(ShaderError::Unsupported { offset, what })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let again = widen_seeded(
                c,
                native,
                p,
                st,
                io,
                res,
                Err(ShaderError::Unsupported { offset, what }),
                &original_needs,
            );
            match again {
                Ok(_) => again,
                Err(ShaderError::Unsupported { what: w, .. })
                    if w != lower::LANE_MASK && !threading::constant_edges(p, st).is_empty() =>
                {
                    deferred_split_joins = true;
                    again
                }
                // (a descriptor joined after a per-lane skip: each lane's own, non-uniform,
                // rather than no translation)
                Err(_) => lower::with_split_joins(|| emit_program(c, native, p, st, io, res)),
            }
        }
        other => other,
    };
    let original = original.map(|(shader, _)| shader);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return settled(original, paired_err);
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return settled(original, paired_err);
    }
    let threaded = (|| -> Result<Form, ShaderError> {
        let tp = ir::thread_edges(p, &edges)?;
        let tst = structure::structure(&tp)?;
        let tio = io::raise(&tp, native)?;
        let tres = resource::track(&tp, &native.layout, native.stage, Some(&tst))?;
        lower::take_needs();
        let attempt = emit_program(c, native, &tp, &tst, &tio, &tres);
        let tneeds = lower::take_needs();
        let out = match attempt {
            // (a descriptor joined after a per-lane skip, as above: widened where possible in a
            // compute program, else each lane's own rather than no translation)
            Err(ShaderError::Unsupported { offset, what }) if what == lower::LANE_MASK => {
                if native.stage == HwStage::Cs {
                    widen_seeded(
                        c,
                        native,
                        &tp,
                        &tst,
                        &tio,
                        &tres,
                        Err(ShaderError::Unsupported { offset, what }),
                        &tneeds,
                    )
                    .or_else(|_| {
                        lower::with_split_joins(|| emit_program(c, native, &tp, &tst, &tio, &tres))
                    })
                } else {
                    lower::with_split_joins(|| emit_program(c, native, &tp, &tst, &tio, &tres))
                }
            }
            r => r,
        };
        out.map(|(shader, _)| shader)
    })();
    if threaded.is_err() && deferred_split_joins {
        let split = lower::with_split_joins(|| emit_program(c, native, p, st, io, res));
        return settled(split.map(|(shader, _)| shader), paired_err);
    }
    settled(threaded, paired_err)
}

#[cfg(test)]
thread_local! {
    /// How many branches the last [`widen`] on this thread took wave-wide, for tests.
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many widened `emit_program` iterations the last [`widen`] on this thread ran, for tests.
    pub(super) static WIDEN_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What [`widen`] stops with for a group barrier in a widened branch's region in a thread group
/// of several console waves.
const BARRIER_IN_WIDE: ShaderError = ShaderError::Unsupported {
    offset: 0,
    what: "a group barrier in a wave-wide branch in a thread group of several console waves",
};

/// Whether a group barrier (`s_barrier`) of `p` stands in the region of one of the branches
/// `wide` names (closing those IR blocks); where the regions are not known (an indirect exit),
/// whether `p` has a group barrier at all.
fn barrier_in_wide(
    p: &ir::Program,
    st: &structure::Structured,
    wide: &std::collections::HashSet<usize>,
) -> bool {
    let barrier = |blk: &ir::Block| blk.insts.iter().any(|i| i.name() == "s_barrier");
    if wide.is_empty() || !p.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(st, true) else {
        return true;
    };
    regions.iter().filter(|(b, _)| wide.contains(b)).any(|(_, region)| {
        region
            .iter()
            .enumerate()
            .any(|(blk, &inside)| inside && p.blocks.get(blk).is_some_and(barrier))
    })
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// A program whose console waves are the host's (the first arm below) is taken wave-wide in
/// a group of several waves too: each wave then takes a widened branch on its own, as the
/// console's waves do, and nothing has the waves meet. That holds only while no group
/// barrier (`s_barrier`) of the program stands in a widened branch's region: a wave that does
/// not enter would leave the others waiting there. Such a program is not widened
/// ([`BARRIER_IN_WIDE`]); `emit_forms` then goes on with the program's other forms.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen_can_run(native: &NativeProgram) -> Result<(), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => Ok(()),
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => Ok(()),
        _ => Err(NOT),
    }
}

/// [`widen`] seeded from an already-run per-lane attempt `(st, io, res)` that left `initial_needs`:
/// skips re-running the un-widened `wide = {}` iteration and reuses `io`.
#[allow(clippy::too_many_arguments)]
fn widen_seeded(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    initial: Result<(Form, Option<u32>), ShaderError>,
    initial_needs: &[usize],
) -> Result<(Form, Option<u32>), ShaderError> {
    widen_can_run(native)?;
    if initial_needs.is_empty() {
        #[cfg(test)]
        {
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
        }
        return initial;
    }
    let wide: std::collections::HashSet<usize> =
        lower::branches_around_of(p, st, res, initial_needs)
            .unwrap_or_default()
            .into_iter()
            .collect();
    if wide.is_empty() {
        #[cfg(test)]
        {
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
        }
        return initial;
    }
    widen_loop(c, native, p, io, None, wide)
}

fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
) -> Result<(Form, Option<u32>), ShaderError> {
    widen_can_run(native)?;
    let io = io::raise(p, native)?;
    let per_lane = if per_lane_resources {
        let st = structure::structure(p)?;
        Some(resource::track(p, &native.layout, native.stage, Some(&st))?)
    } else {
        None
    };
    widen_loop(
        c,
        native,
        p,
        &io,
        per_lane.as_ref(),
        std::collections::HashSet::new(),
    )
}

fn widen_loop(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    io: &io::Io,
    per_lane: Option<&resource::Resources>,
    mut wide: std::collections::HashSet<usize>,
) -> Result<(Form, Option<u32>), ShaderError> {
    // (a thread group of several console waves: see above)
    let several_waves = match native.io {
        crate::native::StageIo::Cs(cs) => {
            cs.threads.iter().product::<u32>() > if native.wave64 { 64 } else { 32 }
        }
        _ => false,
    };
    #[cfg(test)]
    let mut passes = 0usize;
    loop {
        #[cfg(test)]
        {
            passes += 1;
        }
        let st = structure::structure_wide(p, &wide)?;
        if several_waves && barrier_in_wide(p, &st, &wide) {
            return Err(BARRIER_IN_WIDE);
        }
        let tracked;
        let res = match per_lane {
            Some(res) => res,
            None => {
                tracked = resource::track(p, &native.layout, native.stage, Some(&st))?;
                &tracked
            }
        };
        lower::take_needs();
        let r = emit_program(c, native, p, &st, io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = !needs.is_empty()
            && (matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK)
                || matches!(&r, Ok((_, Some(64)))));
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, &st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            {
                WIDENED.set(wide.len());
                WIDEN_PASSES.set(passes);
            }
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, &st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            {
                WIDENED.set(wide.len());
                WIDEN_PASSES.set(passes);
            }
            return r;
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `BEER_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("BEER_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads). A single console wave may also use group memory, since both lanes
/// of each pair access it in console instruction order within one host wave.
fn lane_pairs(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(p)?;
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io = io::raise(p, native)?;
    let res = resource::track(p, &native.layout, native.stage, Some(&st))?;
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, &io, &res));
    lower::take_needs();
    r.map(|(form, wave)| (form.shader, wave))
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(Form, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let mut l = lower::with_idle_lds_reads(by_hash::idle_lds_reads(c), || lower::lower(&parts))?;
    f16native::attempt(&l.dxil, std::mem::take(&mut l.f16_sites));
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: l
            .samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if l.cmp_samplers >> n & 1 != 0 {
                    s.filter |= 0x80;
                }
                s
            })
            .collect(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
        promoted: l.promoted,
    };
    Ok((
        Form {
            shader,
            loop_barriers: l.loop_barriers,
            split_lds_atomics: l.split_lds_atomics,
        },
        wave_size,
    ))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod paired_retry_tests {
    use super::*;

    /// A minimal translated program: what these decisions weigh is which result the program
    /// carries, not what it holds.
    fn host_shader() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted: Promoted::default(),
        }
    }

    /// What the lane-pair capture keeps: a refusal naming a descriptor read only as data
    /// ([`lower::ONLY_DATA`]) -- the one refusal [`emit`] retries with
    /// [`lower::with_measured_descriptors`] -- at the place it was refused at. Every other
    /// refusal names nothing that retry acts on, and a success refuses nothing, so neither
    /// is kept.
    #[test]
    fn lane_pair_capture_keeps_only_data_at_its_place() {
        let data_refused = Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        });
        assert_eq!(
            lane_pair_data_refusal(&data_refused),
            Some((0x2F, lower::ONLY_DATA)),
            "the data refusal is kept, at the place it was refused at",
        );
        // Another refusal names nothing the retry acts on.
        let other_refused = Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        });
        assert_eq!(
            lane_pair_data_refusal(&other_refused),
            None,
            "a refusal naming anything else is not kept",
        );
        // A success refuses nothing.
        let done = Ok((host_shader(), Some(32)));
        assert_eq!(lane_pair_data_refusal(&done), None, "a success refuses nothing");
    }

    /// The final form's own refusal, for the [`settled`] tests.
    fn own_refusal() -> Result<HostShader, ShaderError> {
        Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        })
    }

    /// The final result with the lane-pair refusal preferred: the [`lower::ONLY_DATA`]
    /// refusal stands in for the final form's own refusal -- [`emit`] retries it
    /// alone, and `MEASURED` is set only there -- at the place the lane-pair form was
    /// refused at. Everything else stands as it is.
    #[test]
    fn settled_prefers_the_lane_pair_data_refusal() {
        let paired = Some((0x2F, lower::ONLY_DATA));
        // The retry acts on the lane-pair refusal, so it is the one that stands.
        assert_eq!(
            settled(own_refusal(), paired),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "the lane-pair data refusal stands, at its own place",
        );
        // With no lane-pair refusal, the final form's own refusal stands as it is.
        assert_eq!(
            settled(own_refusal(), None),
            own_refusal(),
            "with nothing to prefer, the final form's refusal stands",
        );
        // A success is never stood in for.
        assert_eq!(settled(Ok(host_shader()), paired), Ok(host_shader()), "a success stands");
        // The retry acts on an `Unsupported` refusal alone: any other result stands as it is.
        assert_eq!(
            settled::<HostShader>(
                Err(ShaderError::Isa {
                    offset: 0x4,
                    reason: "bad isa",
                }),
                paired,
            ),
            Err(ShaderError::Isa {
                offset: 0x4,
                reason: "bad isa",
            }),
            "a refusal that is not `Unsupported` stands",
        );
    }
    #[test]
    fn emit_forms_preserves_only_data_refusal_for_measured_retry() {
        let paired = Some(Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        }));
        assert_eq!(
            paired_or_refused(Ok(host_shader()), paired, 0x1234, true),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "emit_forms must preserve the paired form data-only refusal for the measured retry",
        );
    }

    #[test]
    fn emit_forms_keeps_wave64_fallback_when_lane_pair_data_is_refused() {
        let paired = Some(Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        }));
        let result = paired_or_refused(Ok(host_shader()), paired, 0x1234, false);
        assert!(matches!(result, Ok(shader) if shader.stage == HwStage::Cs));
    }
}
