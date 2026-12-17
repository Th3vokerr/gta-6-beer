//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`beer_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. The screen effects the screen effect
//! options leave out of a program are part of its key too, and only of the
//! keys of the programs they change ([`postfx_key`]). Entries go through
//! `beer-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use beer_pipeline::{Cache, Converter};
use beer_shader::emit::{HostShader, StaticSampler, Strips, UserData};
use beer_shader::resource::RootIndexedView;
use beer_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Probes the host D3D12 device so view-heap limits and host wave width
/// match `beer run` before offline cache warming (`prepare-shaders`).
pub fn prepare_host_for_cache() {
    let _ = crate::host::host();
    crate::descriptor::host::probe_view_limit();
}

/// Translates `container` through the disk shader cache using the exact same
/// cache key as `beer run`.
pub fn warm_container(container: &[u8]) -> Result<HostShader, String> {
    if beer_shader::emit::direct_bindings() && replacement_abi(container, &blake3::hash(container).to_hex()[..16], None) {
        host_shader_unpromoted(container)
    } else {
        host_shader(container)
    }
}

/// Whether `container` is translated without direct bindings because a
/// replacement takes its place: by the live run (`pipeline.rs`, which knows
/// the `stage`) and by preparing the cache (which finds it), so both make
/// and read the same entry. Never with `BEER_DIRECT_BINDINGS` off.
pub(crate) fn replacement_abi(container: &[u8], hash: &str, stage: Option<&str>) -> bool {
    beer_shader::emit::direct_bindings()
        && use_replacement_abi(
            stage,
            |stage| crate::shader_replace::has(hash, stage),
            || {
                let c = beer_shader::Container::parse(container).ok()?;
                let programs = beer_shader::native_programs(c.part(beer_shader::FourCC::DXIL)?.data).ok()?;
                programs.iter().find_map(|p| crate::shader_replace::stage_name(p.stage))
            },
            || postfx_strips(container).any(),
        )
}

/// [`replacement_abi`]: the program's stage is found from its code only
/// when some stage of its hash has a replacement; one with screen effects
/// left out keeps its translation.
fn use_replacement_abi(
    stage: Option<&str>,
    has: impl Fn(&str) -> bool,
    discover: impl FnOnce() -> Option<&'static str>,
    stripped: impl FnOnce() -> bool,
) -> bool {
    let stage = stage.or_else(|| {
        if ["vertex", "pixel", "compute", "mesh"].into_iter().any(&has) { discover() } else { None }
    });
    stage.is_some_and(has) && !stripped()
}

/// Shaders found in the disk cache and newly translated during this process.
pub fn stats() -> (u64, u64) {
    counts()
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`beer_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding),
/// and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes, and every
/// `BEER_` switch a translation reads, `beer_shader::SWITCHES`).
/// Feeds a Rust source file into `hash` with comments (`//...`, `/*...*/`) and
/// inconsequential whitespace stripped so comment-only edits never invalidate
/// the translated shader cache.
fn hash_source_normalized(hash: &mut blake3::Hasher, source: &str) {
    let bytes = source.as_bytes();
    let mut norm = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_str = false;
    let mut in_char = false;
    let mut block_depth = 0usize;
    let mut last_ws = true;
    while i < bytes.len() {
        let b = bytes[i];
        if block_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
                if block_depth == 0 && !last_ws {
                    norm.push(b' ');
                    last_ws = true;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            norm.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                norm.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            last_ws = false;
            i += 1;
            continue;
        }
        if in_char {
            norm.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                norm.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
            last_ws = false;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if b.is_ascii_whitespace() {
            if !last_ws {
                norm.push(b' ');
                last_ws = true;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'\'' && i + 2 < bytes.len() && (bytes[i + 1] == b'\\' || bytes[i + 2] == b'\'') {
            in_char = true;
        }
        norm.push(b);
        last_ws = false;
        i += 1;
    }
    while norm.last() == Some(&b' ') {
        norm.pop();
    }
    hash.update(&(norm.len() as u64).to_le_bytes());
    hash.update(&norm);
}

/// The translator switches' part of [`build`]: each name of
/// `beer_shader::SWITCHES` with the value `value` gives it (`BEER_DIRECT_BINDINGS`
/// among them: translations with direct bindings never share entries with
/// those without).
fn hash_switches(hash: &mut blake3::Hasher, value: impl Fn(&str) -> Option<std::ffi::OsString>) {
    for name in beer_shader::SWITCHES {
        hash.update(name.as_bytes());
        hash.update(b"=");
        if let Some(value) = value(name) {
            hash.update(value.as_encoded_bytes());
        }
        hash.update(&[0]);
    }
}

fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = beer_shader::emit::loop_limit();
        if limit != beer_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "BEER_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        // The translator switches set away from their defaults, once.
        for note in beer_shader::emit::switch_notes() {
            tracing::info!("{note}");
        }
        let mut hash = blake3::Hasher::new();
        for source in beer_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
            hash_source_normalized(&mut hash, source);
        }
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&beer_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&beer_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then) plus its reported max wave size for wave-bound folds:
        // known once the host is made, as it is now.
        hash.update(&[u8::from(beer_shader::emit::host_uses_wave32())]);
        hash.update(&beer_shader::emit::host_max_wave().to_le_bytes());
        hash.update(&beer_shader::emit::host_float_bits().to_le_bytes());
        // And whether the host is NVIDIA's, whose graphics stages read user
        // data at rows the driver cannot know (`beer_shader::emit::USER_ZERO`).
        hash.update(&[u8::from(beer_shader::emit::host_nvidia())]);
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        hash_switches(&mut hash, |name| std::env::var_os(name));
        // And `BEER_FORCE_EARLY_DEPTH=1`, which changes pixel programs: only
        // while on, so a run without it keeps the key as before.
        if beer_shader::emit::force_early_depth() {
            tracing::info!(
                "BEER_FORCE_EARLY_DEPTH=1: pixel programs that export no depth, kill no pixel, rule out \
                 alpha-to-coverage and store nothing are tested for depth before they run (translations kept apart)"
            );
            hash.update(b"BEER_FORCE_EARLY_DEPTH=1\0");
        }
        // And which clean-up passes ran over the translated code.
        hash.update(&beer_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| beer_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`beer_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| beer_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

/// The translation without direct bindings (`BEER_DIRECT_BINDINGS`), for
/// a program whose replacement is written for the bindings of its tables,
/// and for a pipeline whose root signature is refused or too big with them:
/// an entry of its own. With the switch off, the program's translation.
pub(crate) fn host_shader_unpromoted(container: &[u8]) -> Result<HostShader, String> {
    if !beer_shader::emit::direct_bindings() {
        return host_shader(container);
    }
    let translate =
        |c: &[u8]| beer_shader::emit::with_promote_cbvs_disabled(|| beer_shader::emit::translate(c)).map_err(|e| e.to_string());
    translation(container, "shader-replace-base.dxil", translate)
}

/// [`host_shader_unpromoted`] of the quad mask variant.
pub(crate) fn host_shader_quad_unpromoted(container: &[u8]) -> Result<HostShader, String> {
    if !beer_shader::emit::direct_bindings() {
        return host_shader_quad_masked(container);
    }
    let translate = |c: &[u8]| {
        beer_shader::emit::with_promote_cbvs_disabled(|| beer_shader::emit::translate_quad_masked(c)).map_err(|e| e.to_string())
    };
    translation(container, "shader-quad-mask-lean.dxil", translate)
}

/// A mesh or pixel program translated for one mesh pipeline, cut to what its pixel program
/// reads (`beer_shader::emit::translate_trimmed`), with the screen effects left out as for
/// its translation ([`postfx_strips`]). Not kept on disk: the few pipelines that take one
/// translate it once a run (`pipeline::host`).
pub(crate) fn host_shader_trimmed(
    container: &[u8],
    reads: &[beer_shader::emit::Read],
    quad_masked: bool,
) -> Result<HostShader, String> {
    let strips = postfx_strips(container);
    beer_shader::emit::with_postfx_strips(strips, || {
        beer_shader::emit::translate_trimmed(container, reads, quad_masked)
    })
    .map_err(|e| e.to_string())
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    // The screen effects left out of this program ([`postfx_strips`]): set around the
    // translation itself, so every way to it (a cache miss, the retry of an entry that does
    // not read back, no cache) on whatever thread asks for it (a pipeline worker, the prewarm
    // of earlier runs' pipelines, a title thread) translates with them; and part of the key
    // of this program's entry alone ([`postfx_key`]).
    let strips = postfx_strips(container);
    let translate = |c: &[u8]| beer_shader::emit::with_postfx_strips(strips, || translate(c));
    let out = match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            beer_shader::emit::host_uses_wave32(),
            beer_shader::emit::differs_by_diagnostics(container),
            &postfx_key(beer_shader::emit::rules_for(container), strips),
            container,
            translate,
        ),
        None => translate(container),
    };
    if strips.any() {
        stripped(container, id, strips, &out);
    }
    out
}

/// Whether each screen effect is kept, as the settings asked ([`ask_depth_of_field`],
/// [`ask_vignette`], [`ask_dark_edges`], [`ask_heat_haze`]); kept unless asked otherwise.
static KEEP_DEPTH_OF_FIELD: AtomicBool = AtomicBool::new(true);
static KEEP_VIGNETTE: AtomicBool = AtomicBool::new(true);
static KEEP_DARK_EDGES: AtomicBool = AtomicBool::new(true);
static KEEP_HEAT_HAZE: AtomicBool = AtomicBool::new(true);

/// The screen effects left out, as they were asked at the first translation ([`postfx_asked`]).
static ASKED: OnceLock<Strips> = OnceLock::new();

/// Keeps the title's depth of field (`kept`) or leaves it out of the programs that work out a
/// circle of confusion (the `F10` `depth_of_field` row, `BEER_DEPTH_OF_FIELD`). Given by
/// `beer_hle::settings` when it loads, before the title runs: read once, at the first
/// translation, so a later ask changes nothing until the next start.
pub fn ask_depth_of_field(kept: bool) {
    ask(&KEEP_DEPTH_OF_FIELD, kept, "depth_of_field", |s| s.dof);
}

/// Keeps the vignette of the title's final composite (`kept`) or leaves it out (the `F10`
/// `vignette` row, `BEER_VIGNETTE`); as [`ask_depth_of_field`].
pub fn ask_vignette(kept: bool) {
    ask(&KEEP_VIGNETTE, kept, "vignette", |s| s.vignette);
}

/// Keeps the screen gradient behind the dark screen edges (`kept`) or leaves it out of the
/// composite and of the local-exposure grid together (the `F10` `dark_edges` row,
/// `BEER_DARK_EDGES`); as [`ask_depth_of_field`].
pub fn ask_dark_edges(kept: bool) {
    ask(&KEEP_DARK_EDGES, kept, "dark_edges", |s| s.gradient);
}

/// Keeps the heat-haze shimmer distortion (`kept`) or takes the built-in zero-heat-haze skip
/// path in `PS_EarlyComposite_HeatHaze_*` and `CS_*ApplyDiffusionInScattering_HeatHaze` (the
/// `F10` `heat_haze` row, `BEER_HEAT_HAZE`); as [`ask_depth_of_field`].
pub fn ask_heat_haze(kept: bool) {
    ask(&KEEP_HEAT_HAZE, kept, "heat_haze", |s| s.heat_haze);
}

fn ask(keep: &AtomicBool, kept: bool, row: &str, left_out: fn(Strips) -> bool) {
    keep.store(kept, Ordering::Relaxed);
    if let Some(&asked) = ASKED.get()
        && left_out(asked) == kept
    {
        tracing::warn!(
            row,
            kept,
            "screen effects: asked after the first translation, it takes effect at the next start"
        );
    }
}

/// The strips for the screen effects kept or not.
fn strips_of(depth_of_field: bool, vignette: bool, dark_edges: bool, heat_haze: bool) -> Strips {
    Strips {
        vignette: !vignette,
        gradient: !dark_edges,
        dof: !depth_of_field,
        heat_haze: !heat_haze,
    }
}

/// The screen effects left out, read once at the first translation (the settings ask before
/// the title runs, [`ask_depth_of_field`]) and said then when any is. Ported from upstream's
/// `shader_cache` (GPL-3.0-or-later). The translator reads
/// none of them, so they are not in `beer_shader::SWITCHES`: only the programs they change get
/// keys of their own ([`postfx_key`]).
pub(crate) fn postfx_asked() -> Strips {
    *ASKED.get_or_init(|| {
        let asked = strips_of(
            KEEP_DEPTH_OF_FIELD.load(Ordering::Relaxed),
            KEEP_VIGNETTE.load(Ordering::Relaxed),
            KEEP_DARK_EDGES.load(Ordering::Relaxed),
            KEEP_HEAT_HAZE.load(Ordering::Relaxed),
        );
        if asked.any() {
            tracing::info!(
                depth_of_field = !asked.dof,
                vignette = !asked.vignette,
                dark_edges = !asked.gradient,
                heat_haze = !asked.heat_haze,
                "screen effects left out (F10 depth_of_field / vignette / dark_edges / heat_haze, \
                 BEER_DEPTH_OF_FIELD / BEER_VIGNETTE / BEER_DARK_EDGES / BEER_HEAT_HAZE = 0): \
                 the programs they change are translated without them"
            );
        }
        asked
    })
}

/// Which of the screen effects asked to be left out ([`postfx_asked`]) change the program of
/// `container` (`beer_shader::emit::postfx_strips_for`: only a program of exactly the shape
/// looked for); none when none is asked, without a look at the container.
pub(crate) fn postfx_strips(container: &[u8]) -> Strips {
    let asked = postfx_asked();
    if !asked.any() {
        return Strips::default();
    }
    beer_shader::emit::postfx_strips_for(container, asked)
}

/// The key part of a program's rules by hash (`beer_shader::emit::rules_for`), with the screen
/// effects left out of it: `rules` unchanged when none is, so every other program keeps its
/// entry, whatever the options; else a digest of its own for each set of them, so a
/// translation is never served to a run that leaves out other effects.
fn postfx_key(rules: [u8; 32], strips: Strips) -> [u8; 32] {
    if !strips.any() {
        return rules;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(&rules);
    hasher.update(b"postfx strips");
    hasher.update(&[
        u8::from(strips.vignette),
        u8::from(strips.gradient),
        u8::from(strips.dof),
        u8::from(strips.heat_haze),
    ]);
    *hasher.finalize().as_bytes()
}

/// Says that a program was given out with screen effects left out: a warning when it does not
/// translate without them.
fn stripped(container: &[u8], id: &'static str, strips: Strips, out: &Result<HostShader, String>) {
    let hash = blake3::hash(container).to_hex();
    let hash = &hash[..16];
    match out {
        Err(e) => tracing::warn!(
            hash,
            entry = id,
            ?strips,
            error = %e,
            "screen effects left out: the program does not translate without them"
        ),
        Ok(_) => tracing::debug!(hash, entry = id, ?strips, "screen effects left out of this program"),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = beer_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`beer_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`beer_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = beer_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

/// The entry format's name: `VSH1` for a translation that binds nothing
/// directly (every translation with `BEER_DIRECT_BINDINGS` off, written as
/// it always was), `VSH5` for one with direct bindings, whose list follows
/// the `VSH1` fields ([`beer_shader::emit::Promoted`]).
const MAGIC: &[u8; 4] = b"VSH1";
const MAGIC_DIRECT: &[u8; 4] = b"VSH5";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let direct = s.promoted != beer_shader::emit::Promoted::default();
    let mut out = if direct { MAGIC_DIRECT.to_vec() } else { MAGIC.to_vec() };
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    if direct {
        encode_promoted(&mut out, &s.promoted);
    }
    out
}

/// The direct bindings of a `VSH5` entry, after its `VSH1` fields.
fn encode_promoted(out: &mut Vec<u8>, p: &beer_shader::emit::Promoted) {
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    word(out, p.cbvs.len() as u32);
    for &(reg, slot, entry) in &p.cbvs {
        for v in [u32::from(reg), u32::from(slot), entry] {
            word(out, v);
        }
    }
    word(out, p.srvs.len() as u32);
    for &(reg, slot, entry, bytes) in &p.srvs {
        for v in [u32::from(reg), u32::from(slot), entry, bytes] {
            word(out, v);
        }
    }
    for list in [&p.table_srvs, &p.samplers, &p.table_uavs] {
        word(out, list.len() as u32);
        for &(reg, slot, entry, last) in list {
            for v in [u32::from(reg), u32::from(slot), entry, u32::from(last)] {
                word(out, v);
            }
        }
    }
    for v in [u32::from(p.bundle), u32::from(p.raw_uav_shift_base), u32::from(p.packed_shifts)] {
        word(out, v);
    }
}

/// [`encode_promoted`] read back.
fn decode_promoted(word: &mut impl FnMut() -> Option<u32>) -> Option<beer_shader::emit::Promoted> {
    let byte = |v: u32| u8::try_from(v).ok();
    let mut p = beer_shader::emit::Promoted::default();
    let n = word()? as usize;
    for _ in 0..n.min(4096) {
        p.cbvs.push((byte(word()?)?, byte(word()?)?, word()?));
    }
    let n = word()? as usize;
    for _ in 0..n.min(4096) {
        p.srvs.push((byte(word()?)?, byte(word()?)?, word()?, word()?));
    }
    let mut lists = [Vec::new(), Vec::new(), Vec::new()];
    for list in &mut lists {
        let n = word()? as usize;
        for _ in 0..n.min(4096) {
            list.push((byte(word()?)?, byte(word()?)?, word()?, byte(word()?)?));
        }
    }
    let [table_srvs, samplers, table_uavs] = lists;
    (p.table_srvs, p.samplers, p.table_uavs) = (table_srvs, samplers, table_uavs);
    p.bundle = byte(word()?)?;
    p.raw_uav_shift_base = byte(word()?)?;
    p.packed_shifts = match word()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    Some(p)
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    let direct = match r.take(4)? {
        m if m == MAGIC => false,
        m if m == MAGIC_DIRECT => true,
        _ => return None,
    };
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let promoted = if direct {
        let p = decode_promoted(&mut || r.word())?;
        // A `VSH5` entry always binds something directly or packs shifts.
        if p == beer_shader::emit::Promoted::default() {
            return None;
        }
        p
    } else {
        beer_shader::emit::Promoted::default()
    };
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        promoted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stripped_program_gets_a_key_of_its_own() {
        let none = Strips::default();
        // Nothing left out: the key part is the rules' own, as before the strips existed.
        assert_eq!(postfx_key([7; 32], none), [7; 32]);
        assert_eq!(postfx_key([0; 32], none), [0; 32]);
        let keys = [
            postfx_key([7; 32], Strips { vignette: true, ..none }),
            postfx_key([7; 32], Strips { gradient: true, ..none }),
            postfx_key([7; 32], Strips { dof: true, ..none }),
            postfx_key([7; 32], Strips { heat_haze: true, ..none }),
            postfx_key([7; 32], Strips { vignette: true, gradient: true, ..none }),
            postfx_key([7; 32], Strips { vignette: true, gradient: true, dof: true, heat_haze: true }),
        ];
        for (n, key) in keys.iter().enumerate() {
            assert_ne!(*key, [7; 32]);
            assert!(keys[n + 1..].iter().all(|other| other != key));
        }
        // And of the rules too.
        assert_ne!(postfx_key([8; 32], Strips { vignette: true, ..none }), keys[0]);
    }

    fn sample_shader() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![1, 2, 3, 4, 5],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: vec![3],
            root_srvs: vec![beer_shader::emit::SLOT_TABLES],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: vec![(2, 8)],
            half_accesses: 1,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: vec![(2, 0)],
            promoted: Default::default(),
        }
    }

    #[test]
    fn an_entry_without_direct_bindings_keeps_the_first_format() {
        let s = sample_shader();
        let bytes = encode(&s);
        assert_eq!(&bytes[..4], b"VSH1");
        assert_eq!(decode(&bytes), Some(s));
    }

    #[test]
    fn an_entry_with_direct_bindings_round_trips() {
        let mut s = sample_shader();
        s.root_cbvs.push(beer_shader::emit::PROMOTED_CBV_BASE);
        s.promoted = beer_shader::emit::Promoted {
            cbvs: vec![(128, 2, 0)],
            srvs: vec![(128, 2, 1, 64)],
            table_srvs: vec![(0, 2, 3, 11), (1, 2, 4, 0x82), (2, 2, 5, 7)],
            bundle: 2,
            samplers: vec![(0, u8::MAX, 4, 3)],
            table_uavs: vec![(0, 1, 0, 11)],
            raw_uav_shift_base: 1,
            packed_shifts: true,
        };
        let bytes = encode(&s);
        assert_eq!(&bytes[..4], b"VSH5");
        assert_eq!(decode(&bytes), Some(s.clone()));
        // Cut short, or with something after it: unreadable, translated again.
        assert_eq!(decode(&bytes[..bytes.len() - 4]), None);
        let mut longer = bytes.clone();
        longer.extend([0; 4]);
        assert_eq!(decode(&longer), None);
        // A `VSH1` entry read back has no direct bindings.
        s.promoted = Default::default();
        assert_eq!(decode(&encode(&s)).map(|d| d.promoted), Some(Default::default()));
    }

    #[test]
    fn direct_bindings_have_a_key_of_their_own() {
        let key = |direct: Option<&str>| {
            let mut hash = blake3::Hasher::new();
            hash_switches(&mut hash, |name| (name == "BEER_DIRECT_BINDINGS").then_some(direct).flatten().map(Into::into));
            *hash.finalize().as_bytes()
        };
        assert_ne!(key(None), key(Some("1")));
        assert_ne!(key(Some("0")), key(Some("1")));
        assert!(beer_shader::SWITCHES.contains(&"BEER_DIRECT_BINDINGS"));
    }

    #[test]
    fn preparing_and_the_run_choose_the_same_bindings() {
        let has = |stage: &str| stage == "pixel";
        // The run knows the stage; preparing finds it from the code.
        assert!(use_replacement_abi(Some("pixel"), has, || unreachable!(), || false));
        assert!(use_replacement_abi(None, has, || Some("pixel"), || false));
        // A replacement of another stage of the same hash is not this one's.
        assert!(!use_replacement_abi(Some("vertex"), has, || unreachable!(), || false));
        assert!(!use_replacement_abi(None, has, || Some("vertex"), || false));
        // No replacement: the code is not read.
        assert!(!use_replacement_abi(None, |_| false, || panic!("read"), || false));
        // Screen effects left out: the translation is used, with its bindings.
        assert!(!use_replacement_abi(Some("pixel"), has, || unreachable!(), || true));
    }

    #[test]
    fn each_effect_left_out_is_its_own_strip() {
        let none = Strips::default();
        // Every effect kept, as by default: nothing is left out.
        assert_eq!(strips_of(true, true, true, true), none);
        assert!(!strips_of(true, true, true, true).any());
        assert_eq!(strips_of(false, true, true, true), Strips { dof: true, ..none });
        assert_eq!(strips_of(true, false, true, true), Strips { vignette: true, ..none });
        assert_eq!(strips_of(true, true, false, true), Strips { gradient: true, ..none });
        assert_eq!(strips_of(true, true, true, false), Strips { heat_haze: true, ..none });
        assert_eq!(
            strips_of(false, false, false, false),
            Strips { vignette: true, gradient: true, dof: true, heat_haze: true }
        );
    }
}
