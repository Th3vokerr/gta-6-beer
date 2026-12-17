//! Our own compiled shaders in place of the translator's output, chosen by
//! the title program's hash (the binding contract: `shaders/replace/README.md`).
//!
//! The folder ([`folder`]) is `BEER_SHADER_REPLACE=<folder>` when that is
//! set, else the first that exists of `shader-replace` in the executable's
//! folder (a distribution's layout) and `..\..\shader-replace` from it (the
//! build tree: the executable is `target\<target>\<profile>\beer.exe`,
//! and the build compiles the replacements into `target\shader-replace`).
//! `beer run` and `translate` stop at their start, with the folders
//! they looked for, when none is found or it cannot be read ([`open`]):
//! the programs the layer runs are those with their replacements.
//!
//! The folder holds `<hash>.<stage>.dxil`: the 16 hex digits the layer
//! prints for a program, and `vertex`, `pixel`, `compute` or `mesh`. Only
//! the code is replaced: the translation still runs (or comes from the
//! shader cache, which therefore never holds a replacement) and its
//! [`HostShader`] is kept, its `dxil` swapped for the file's bytes. So a
//! replacement binds a subset of what the translation binds; that is
//! checked against the container's `PSV0` at the program's first use.
//!
//! The folder is read once per process, at [`open`]; every file is checked
//! then and a file that is not a usable container is refused with one
//! line. A refused file, or a replacement whose bindings the host does not
//! declare, leaves the translation in place.
//!
//! Beside a container, `<hash>.<stage>.views` declares the structure views
//! the replacement traces with ray queries ([`View`]): what the translation
//! of a program in `sites::TABLE` declares when its walk is substituted, for
//! a program whose walk is not. [`apply`] adds them to the translation's
//! interface. A view declared with `positions` also has its top level's
//! instance array and the pool of the triangles' positions (`crate::rt`) and
//! the counters (`u252`) bound, for the replacement's position reads. A
//! `heap` line says the replacement also traces structures it picks from the
//! view heap by index, which the layer shows in their slots (`crate::rt`
//! "heap slots").
//!
//! A program that does not translate has no interface to take. Its
//! replacement comes with `<hash>.<stage>.interface` ([`Interface`]): the
//! interface is made from the console's layout and that file
//! ([`without_translation`]).
//!
//! With `BEER_DIRECT_BINDINGS=1`, a replacement can bind views of its tables
//! directly, as the translation does then, and says which with sidecar files
//! beside it: `.cbvs` (constant views as root views), `.srvs` (raw views as
//! root views), `.tsrvs` (views with a one-view table each) and `.tuavs`
//! (writable views). A replacement written that way is shipped as
//! `<hash>.<stage>.direct.dxil` with `<hash>.<stage>.direct.<sidecar>`: with
//! the switch on it takes the place of `<hash>.<stage>.dxil` and its files,
//! with the switch off it and every sidecar are left unread.
//! `<hash>.<stage>.hdr.dxil` is the HDR tone mapper's replacement of a
//! program (`crate::tonemap`). [`open`] passes over these; they are read at
//! the first lookup of a run whose tone mapper is on, and then take the
//! place of the plain file of the same program ([`hdr_files`]). With the
//! tone mapper off they are never read. They may bind the layer's
//! constants (`b13 space50`), which the host adds to their pipelines
//! ([`layer_constants`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use beer_shader::emit::sites::{RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, USER_RTAS, is_rtas_slot};
use beer_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, StaticSampler, USER_DATA_SPACE,
    USER_GROUP_BASE, UserData,
};
use beer_shader::{Container, DxilProgram, FourCC, HwStage, NativeProgram, ResourceType, RootType, ShaderKind};

/// The stages a replacement can be for, as the layer names them.
const STAGES: [(&str, ShaderKind); 4] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
];

/// The layer's name of a translated program's stage.
pub fn stage_name(stage: HwStage) -> Option<&'static str> {
    match stage {
        HwStage::Vs => Some("vertex"),
        HwStage::Ps => Some("pixel"),
        HwStage::Cs => Some("compute"),
        HwStage::Ms => Some("mesh"),
        _ => None,
    }
}

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3 to 5 SRV (typed, raw,
    /// structured), 6 to 9 UAV (the same, and structured with a counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// The DXIL resource kind (its dimension), in the records of `PSV0`
    /// version 1 and later.
    resource_kind: Option<u32>,
}

/// DXIL's resource kind of a `RaytracingAccelerationStructure`.
const KIND_STRUCTURE: u32 = 16;

impl Binding {
    /// Whether the resource is a `RaytracingAccelerationStructure` (a raw
    /// SRV by its type).
    fn structure(&self) -> bool {
        self.resource_kind == Some(KIND_STRUCTURE)
    }

    /// Whether it is a view of `shape` (a sidecar's: the low seven bits a
    /// DXIL resource kind; `PSV0` has no unsigned flag, and records without
    /// a dimension tell only raw from typed).
    fn matches_shape(&self, shape: u8) -> bool {
        let dimension = shape & 0x7f;
        (self.kind == 4) == (dimension == 11) && self.resource_kind.is_none_or(|k| k == u32::from(dimension))
    }
}

/// A structure view a replacement declares: the host top level bound at
/// `t<SLOT_RTAS + k> space1` is the one the title's view names that begins
/// at dword `dword` of the descriptor table at root parameter `slot`, as the
/// translation of a substituted walk declares it (`emit::sites`: root SRV
/// `SLOT_RTAS + k` and a user-data dword of kind `USER_RTAS + k` naming the
/// table and dword, which the shader does not read).
///
/// With `positions` (the word after the dword): also the root UAVs
/// `u<SLOT_INSTANCES + k> space1`, the instance array of that top level,
/// `u<SLOT_POOL> space1`, the pool of the bottom levels' copies of their
/// triangles' positions, and `u<SLOT_RT_COUNTS> space1`, the counters the
/// replacement adds to (`crate::rt::POSITION_COUNTS_AT`), all read only but
/// the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure() => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// A replacement filename's 16 lowercase hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ReplacementHash(u64);

impl ReplacementHash {
    fn parse(hash: &str) -> Option<Self> {
        if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        u64::from_str_radix(hash, 16).ok().map(Self)
    }
}

impl std::fmt::Display for ReplacementHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

type ReplacementKey = (ReplacementHash, &'static str);

/// The sidecars of the replacements shipped with direct bindings, as built
/// in: a folder whose sidecars differ from them (an update that copied the
/// code and not its sidecars) has those replacements refused. Compared
/// parsed, so line ends and comments do not matter.
macro_rules! direct_sidecars {
    ($stem:literal) => {
        ($stem, [
            include_str!(concat!("../../../shaders/replace/", $stem, ".direct.cbvs")),
            include_str!(concat!("../../../shaders/replace/", $stem, ".direct.srvs")),
            include_str!(concat!("../../../shaders/replace/", $stem, ".direct.tsrvs")),
            include_str!(concat!("../../../shaders/replace/", $stem, ".direct.tuavs")),
        ])
    };
}

const DIRECT_SHIPPED: &[(&str, [&str; 4])] = &[
    direct_sidecars!("2dc364df5d3278b8.compute"),
    direct_sidecars!("34fb51b8a0312e82.compute"),
    direct_sidecars!("940c2635dc1312f4.compute"),
    direct_sidecars!("f0c91b4d2578f5bf.compute"),
];

/// The sidecar extensions of direct bindings.
const SIDECARS: [&str; 4] = ["cbvs", "srvs", "tsrvs", "tuavs"];

/// A usable file of the folder.
struct File {
    path: PathBuf,
    /// The container, its digest set if the file's did not match.
    bytes: Vec<u8>,
    /// Whether the file's digest was wrong (zero: compiled without
    /// validation) and was set.
    digest_set: bool,
    bindings: Vec<Binding>,
    /// The structure views its `.views` file declares (none without one).
    views: Vec<View>,
    /// Its `.views` file has a `heap` line: it picks structures from the view heap.
    heap: bool,
    /// Constant views bound directly, by its `.cbvs` file: (b register,
    /// table root parameter, table entry).
    cbvs: Vec<(u8, u8, u32)>,
    /// Raw views bound directly as root views, by its `.srvs` file: (t
    /// register, table root parameter, table entry, most bytes read).
    srvs: Vec<(u8, u8, u32, u32)>,
    /// The user-data dword of their shifts (`USER_PROMOTED_SRV_SHIFTS`),
    /// by `.srvs` or `.tsrvs`.
    srv_shift_dword: Option<u32>,
    /// Views with a one-view table each in `space2`, by its `.tsrvs` file:
    /// (t register, table root parameter, table entry, shape).
    tsrvs: Vec<(u8, u8, u32, u8)>,
    tsrv_shift_dword: Option<u32>,
    /// Writable views in `space2`, by its `.tuavs` file, as `tsrvs`.
    tuavs: Vec<(u8, u8, u32, u8)>,
    /// Its `.interface` file, for a program that does not translate.
    interface: Option<Interface>,
}

impl File {
    /// A binding of its code that binds a view of its tables directly and
    /// that no sidecar declares (an update that copied the code and not its
    /// sidecars).
    fn missing_direct(&self) -> Option<&Binding> {
        use beer_shader::emit::{PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE};
        fn covered(first: u32, last: u32, has: impl Fn(u8) -> bool) -> bool {
            (first..=last).all(|r| u8::try_from(r).is_ok_and(&has))
        }
        self.bindings.iter().find(|b| match (b.space, b.kind) {
            (ROOT_CBV_SPACE, 2) => {
                !covered(b.lower.max(PROMOTED_CBV_BASE.into()), b.upper, |r| self.cbvs.iter().any(|v| v.0 == r))
            }
            // Higher registers are the structures' and the host's own.
            (ROOT_CBV_SPACE, 4) if !b.structure() => {
                let first = b.lower.max(PROMOTED_SRV_BASE.into());
                let last = b.upper.min(u32::from(SLOT_RTAS) - 1);
                !covered(first, last, |r| self.srvs.iter().any(|v| v.0 == r))
            }
            (PROMOTED_TABLE_SRV_SPACE, 3 | 4) => !covered(b.lower, b.upper, |r| {
                self.tsrvs.iter().any(|&(t, _, _, shape)| t == r && b.matches_shape(shape))
            }),
            (PROMOTED_TABLE_SRV_SPACE, 6) => !covered(b.lower, b.upper, |r| {
                self.tuavs.iter().any(|&(u, _, _, shape)| u == r && b.matches_shape(shape))
            }),
            (PROMOTED_TABLE_SRV_SPACE, 5 | 7..=9) => true,
            _ => false,
        })
    }

    /// Both kinds of raw view take their shifts from one user-data dword:
    /// root views from bit 0 up, table views from bit 30 down, by register.
    fn validate_shifts(&self) -> Result<(), String> {
        use beer_shader::emit::PROMOTED_SRV_BASE;
        if let (Some(root), Some(table)) = (self.srv_shift_dword, self.tsrv_shift_dword)
            && root != table
        {
            return Err(format!(".srvs and .tsrvs disagree on the shift dword ({root} and {table})"));
        }
        for &(t, _, _, shape) in &self.tsrvs {
            if shape != 11 {
                continue;
            }
            if self.srv_shift_dword.or(self.tsrv_shift_dword).is_none() {
                return Err("a raw table view without a shift dword".to_owned());
            }
            let root = PROMOTED_SRV_BASE + (15 - t);
            if self.srvs.iter().any(|s| s.0 == root) {
                return Err(format!("t{root} space1 and raw t{t} space2 take the same shift bits"));
            }
        }
        Ok(())
    }

    /// The sidecars of a shipped replacement are the ones built in
    /// ([`DIRECT_SHIPPED`]).
    fn validate_shipped(&self, sidecars: &[&str; 4]) -> Result<(), String> {
        let [cbvs, srvs, tsrvs, tuavs] = sidecars;
        let (shift, roots) = srvs_of(srvs)?;
        let (table_shift, tables) = tsrvs_of(tsrvs)?;
        if self.cbvs != cbvs_of(cbvs)?
            || self.srvs != roots
            || self.srv_shift_dword != Some(shift)
            || self.tsrvs != tables
            || self.tsrv_shift_dword != table_shift
            || self.tuavs != tuavs_of(tuavs)?
        {
            return Err("its sidecars differ from the shipped ones".to_owned());
        }
        Ok(())
    }

    /// Its sidecars cover what its code binds directly, and for a shipped
    /// one (`shipped`), are the shipped ones and declare nothing its code
    /// does not bind.
    fn validate_sidecars(&self, shipped: Option<&[&str; 4]>) -> Result<(), String> {
        use beer_shader::emit::PROMOTED_TABLE_SRV_SPACE;
        if let Some(binding) = self.missing_direct() {
            return Err(format!("no sidecar declares {binding}"));
        }
        self.validate_shifts()?;
        let Some(sidecars) = shipped else {
            return Ok(());
        };
        self.validate_shipped(sidecars)?;
        let bound = |space, kind, reg: u8| {
            self.bindings
                .iter()
                .any(|b| b.space == space && b.kind == kind && (b.lower..=b.upper).contains(&u32::from(reg)))
        };
        if self.cbvs.iter().any(|b| !bound(ROOT_CBV_SPACE, 2, b.0))
            || self.srvs.iter().any(|t| !bound(ROOT_CBV_SPACE, 4, t.0))
            || self.tsrvs.iter().any(|t| !bound(PROMOTED_TABLE_SRV_SPACE, if t.3 == 11 { 4 } else { 3 }, t.0))
            || self.tuavs.iter().any(|u| !bound(PROMOTED_TABLE_SRV_SPACE, 6, u.0))
        {
            return Err("a sidecar declares a register its code does not bind".to_owned());
        }
        Ok(())
    }

    /// Whether it binds views of its tables directly (`BEER_DIRECT_BINDINGS`).
    fn binds_directly(&self) -> bool {
        !self.cbvs.is_empty() || !self.srvs.is_empty() || !self.tsrvs.is_empty() || !self.tuavs.is_empty()
    }
}

/// The usable files of the folder, or why the folder was not read.
static FOLDER: OnceLock<Result<HashMap<ReplacementKey, File>, String>> = OnceLock::new();
/// The folder [`open`] read, for the HDR tone mapper's files ([`hdr_files`]).
static DIR: OnceLock<PathBuf> = OnceLock::new();
/// The HDR tone mapper's usable files, read at the first lookup with the
/// tone mapper on ([`hdr_files`]); never read otherwise.
static HDR_FILES: OnceLock<HashMap<ReplacementKey, File>> = OnceLock::new();
/// What names the HDR tone mapper's replacements.
const HDR_SUFFIX: &str = ".hdr.dxil";
/// The programs whose replacement in use binds the layer's constants, by
/// hash: at most one per HDR file ([`layer_constants`]).
static LAYER: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());
static LAYER_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Programs replaced; files refused (when the folder was read, or at a
/// program's first use); files whose program does not translate.
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static UNTRANSLATED: AtomicU64 = AtomicU64::new(0);
/// Programs replaced without a translation (an interface from the layout and the file).
static WITHOUT: AtomicU64 = AtomicU64::new(0);

/// The programs whose replacement in use picks structures from the view heap, by hash.
static HEAP: std::sync::Mutex<Vec<ReplacementHash>> = std::sync::Mutex::new(Vec::new());

/// What `<hash>.<stage>.interface` declares, one per line (`#` begins a comment):
/// - `user <index> group-base`: user-data dword `index` is the number of the first thread
///   group in x (`USER_GROUP_BASE`), which a dispatch in parts sets;
/// - `strides`: the root SRV `t<SLOT_STRIDES> space1`, the stride table of the view heap's
///   buffer views, which also has those views made ready for the dispatch;
/// - `sampler <n> <w0> <w1> <w2> <w3> [compare]`: the immediate sampler `s<n> space0`, the
///   console's four sampler words in hex (a comparison sampler with `compare`), `n` from 0
///   without gaps.
///
/// The rest of the interface is the console layout's (see [`without_translation`]).
#[derive(Debug, Clone, Default)]
struct Interface {
    group_base: Option<u32>,
    strides: bool,
    samplers: Vec<([u32; 4], bool)>,
}

/// The usable file for program `hash` of `stage`.
fn file(hash: &str, stage: &str) -> Option<&'static File> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    let key = (ReplacementHash::parse(hash)?, stage);
    if crate::tonemap::wanted()
        && let Some(file) = hdr_files().get(&key)
    {
        return Some(file);
    }
    let file = files().get(&key)?;
    // One that binds directly, where direct bindings are kept out (a
    // translation made without them on this thread): the translation.
    if file.binds_directly() && !beer_shader::emit::promote_bindings_enabled() {
        return None;
    }
    Some(file)
}

/// The HDR tone mapper's files of the folder [`open`] read, read the first
/// time they are asked for.
fn hdr_files() -> &'static HashMap<ReplacementKey, File> {
    HDR_FILES.get_or_init(|| DIR.get().map(|dir| read_hdr(dir)).unwrap_or_default())
}

/// The usable `<hash>.<stage>.hdr.dxil` files of `dir`.
fn read_hdr(dir: &Path) -> HashMap<ReplacementKey, File> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(HDR_SUFFIX)))
        .collect();
    paths.sort();
    let mut files = HashMap::new();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
        match load_as(&path, &name, HDR_SUFFIX) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                REFUSED.fetch_add(1, Relaxed);
                tracing::warn!(file = %path.display(), "HDR tone mapper: shader replacement refused: {why}; the plain one is used");
            }
        }
    }
    tracing::info!(folder = %dir.display(), usable = files.len(), "HDR tone mapper: its shader replacements read");
    files
}

/// Reads the folder, once. Called at the start of `beer run` and
/// `translate`, before any program is translated; each stops on the error,
/// which names the folders looked for.
pub fn open() -> Result<(), String> {
    FOLDER
        .get_or_init(|| {
            folder().and_then(|dir| {
                let files = read(&dir);
                let _ = DIR.set(dir);
                files
            })
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

/// The usable files, read by [`open`] at the start.
fn files() -> &'static HashMap<ReplacementKey, File> {
    FOLDER.get().and_then(|f| f.as_ref().ok()).expect("shader_replace::open succeeded at the start")
}

/// A deterministic digest of every active shader replacement (bytes, `.views`,
/// and `.interface`), for the pipeline warm manifest (`pipeline::manifest`).
pub(crate) fn identity() -> [u8; 32] {
    static IDENTITY: OnceLock<[u8; 32]> = OnceLock::new();
    *IDENTITY.get_or_init(|| {
        let mut hash = blake3::Hasher::new();
        let Some(Ok(files)) = FOLDER.get() else {
            hash.update(b"no shader replacements");
            return *hash.finalize().as_bytes();
        };
        let mut keys: Vec<&ReplacementKey> = files.keys().collect();
        keys.sort_unstable_by_key(|k| (k.0.0, k.1));
        hash.update(&(keys.len() as u64).to_le_bytes());
        for key in keys {
            let file = &files[key];
            hash.update(&key.0.0.to_le_bytes());
            hash.update(&(key.1.len() as u64).to_le_bytes());
            hash.update(key.1.as_bytes());
            hash.update(&(file.bytes.len() as u64).to_le_bytes());
            hash.update(&file.bytes);
            hash.update(&[u8::from(file.heap)]);
            hash.update(&(file.views.len() as u64).to_le_bytes());
            for v in &file.views {
                hash.update(&v.slot.to_le_bytes());
                hash.update(&v.dword.to_le_bytes());
                hash.update(&[u8::from(v.positions)]);
            }
            // (only a replacement that binds directly: the digest of the
            // others is as it was)
            if file.binds_directly() {
                hash.update(b"direct");
                hash.update(&(file.cbvs.len() as u64).to_le_bytes());
                for &(reg, slot, entry) in &file.cbvs {
                    hash.update(&[reg, slot]);
                    hash.update(&entry.to_le_bytes());
                }
                hash.update(&(file.srvs.len() as u64).to_le_bytes());
                for &(reg, slot, entry, bytes) in &file.srvs {
                    hash.update(&[reg, slot]);
                    hash.update(&entry.to_le_bytes());
                    hash.update(&bytes.to_le_bytes());
                }
                for dword in [file.srv_shift_dword, file.tsrv_shift_dword] {
                    hash.update(&[u8::from(dword.is_some())]);
                    hash.update(&dword.unwrap_or(0).to_le_bytes());
                }
                for list in [&file.tsrvs, &file.tuavs] {
                    hash.update(&(list.len() as u64).to_le_bytes());
                    for &(reg, slot, entry, shape) in list {
                        hash.update(&[reg, slot, shape]);
                        hash.update(&entry.to_le_bytes());
                    }
                }
            }
            match &file.interface {
                Some(iface) => {
                    hash.update(&[1]);
                    hash.update(&[u8::from(iface.group_base.is_some())]);
                    hash.update(&iface.group_base.unwrap_or(0).to_le_bytes());
                    hash.update(&[u8::from(iface.strides)]);
                    hash.update(&(iface.samplers.len() as u64).to_le_bytes());
                    for (words, cmp) in &iface.samplers {
                        for w in words {
                            hash.update(&w.to_le_bytes());
                        }
                        hash.update(&[u8::from(*cmp)]);
                    }
                }
                None => {
                    hash.update(&[0]);
                }
            }
        }
        // The HDR tone mapper's files, where they replace the plain ones;
        // nothing is added with it off, so the digest is as without them.
        if crate::tonemap::wanted() {
            let hdr = hdr_files();
            let mut keys: Vec<&ReplacementKey> = hdr.keys().collect();
            keys.sort_unstable_by_key(|k| (k.0.0, k.1));
            hash.update(b"hdr tone mapper");
            hash.update(&(keys.len() as u64).to_le_bytes());
            for key in keys {
                hash.update(&key.0.0.to_le_bytes());
                hash.update(key.1.as_bytes());
                hash.update(&(hdr[key].bytes.len() as u64).to_le_bytes());
                hash.update(&hdr[key].bytes);
            }
        }
        *hash.finalize().as_bytes()
    })
}

/// The replacements' folder: `BEER_SHADER_REPLACE` when set, else the
/// first that exists of `<executable's folder>\shader-replace` and
/// `<executable's folder>\..\..\shader-replace`.
fn folder() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("BEER_SHADER_REPLACE") {
        return Ok(PathBuf::from(dir));
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("no replacement shaders: the executable's folder is not known ({e})"))?;
    let at = exe.parent().unwrap_or(Path::new("."));
    let looked: Vec<PathBuf> =
        [Some(at), at.parent().and_then(Path::parent)].into_iter().flatten().map(|d| d.join("shader-replace")).collect();
    looked.iter().find(|d| d.is_dir()).cloned().ok_or_else(|| {
        let looked: Vec<String> = looked.iter().map(|d| d.display().to_string()).collect();
        format!(
            "no replacement shaders: none of these folders exists: {} (BEER_SHADER_REPLACE=<folder> names another)",
            looked.join(", ")
        )
    })
}

/// Replacements that shipped broken and are no longer shipped. A launcher
/// update only adds and overwrites files, so their `.dxil` can still be in
/// an installed folder; skipping them by name keeps the translation in use.
/// Take a name out of this list when a fixed replacement comes back.
const RETIRED: &[&str] = &[
    // Issue #16: vertex explosions on palms, plants and ground cover (v0.4.6–v0.4.8). Their
    // rewrite ships in `MESH_EXTRA`, off by default.
    "a6a6702e5c2a8ba9.mesh",
    "b7a81f5b96f4ca93.mesh",
    // Issue #109 / #123 / #31 / #63 / #80: orphaned foliage pixel replacements (paired with the
    // retired mesh shaders above) plus hand-written graphics-stage replacements whose constant-row
    // user-data cbuffer reads bypass the #2811 NVIDIA USER_ZERO fix (black objects, red foliage
    // flicker, and tree model swapping on NVIDIA).
    "64ea0f3428db6a24.pixel",
    "6539386abadf88c7.pixel",
    "43e24028d4a1faef.pixel",
    "43fc2af1f70920f1.pixel",
    "456f02b52910aabc.pixel",
    "2d0cace65bc05bb2.pixel",
    "e732a8b4bea4c0dd.vertex",
    "1d7b30217b395cd8.vertex",
    "23f70fe3863757dc.vertex",
    "25ebc92075b62822.vertex",
    "72c739b61097456d.vertex",
    "f841ad74ec6e7367.mesh",
    "5bd95fdec765c0d6.mesh",
    // #663, #675: the 0.6.0 local light march leaves bright blocks in nightclub fog.
    "6697dff15287e544.compute",
];

/// Replacements new in 0.11, on unless `BEER_REPLACE_NEW=0` (for the A/B): compute
/// programs (the light probes' filter without 64-bit divides, the ray bins' offsets in
/// one pass per wave, the depth dilation, the ray-traced shadows' tile classes, a
/// 16-bit matrix multiply, the exposure histogram) and two full-screen pixel programs
/// (the clustered deferred lighting, standard and cloth, and the colour-grading
/// composite that also fixes a box of bloom). None reads user data at a fixed row in
/// a mesh pipeline, so the NVIDIA fix below does not apply to them.
const NEW: &[&str] = &[
    "27eda70a9b51b1b7.compute",
    "2809db6c31de483d.compute",
    "488b12f581b37bfc.compute",
    "4e9b58cc637d9272.compute",
    "67353810417f6c19.compute",
    "f8425d3c03df62a0.compute",
    "fd46520032208bed.compute",
    "1cd9bc634417a981.pixel",
    "78a7a69c077ecfdc.pixel",
    "6318f669e4f17d65.pixel",
];

/// Replacements of mesh pipelines' programs, off unless `BEER_REPLACE_MESH_EXTRA=1`:
/// they read user data at fixed rows, which NVIDIA drivers can answer stale in the
/// pixel programs of mesh pipelines (the reason `USER_ZERO` exists, and the retired
/// list above), so they wait for a check on NVIDIA and other cards.
const MESH_EXTRA: &[&str] = &[
    "3084ebdc38f9b9ec.pixel",
    "41a3abc010f0e04d.pixel",
    "47ec43235084505f.pixel",
    "b0e293b1b8fa5a77.pixel",
    "d9fcb8a4425fc59b.pixel",
    "59b1ba494f18c894.pixel",
    "89a622617919c92a.mesh",
    "adc5c689b0552cc2.mesh",
];

/// Why `name` is left to the translation this run, if it is held back by
/// `BEER_REPLACE_NEW=0` or not asked for by `BEER_REPLACE_MESH_EXTRA=1`.
fn held(name: &str) -> Option<&'static str> {
    let on = |var: &str| std::env::var(var).ok().map(|v| v.trim().to_owned());
    held_for(name, on("BEER_REPLACE_NEW").as_deref(), on("BEER_REPLACE_MESH_EXTRA").as_deref())
}

/// [`held`] for the two switches' values.
fn held_for(name: &str, new: Option<&str>, mesh_extra: Option<&str>) -> Option<&'static str> {
    let is = |list: &[&str]| list.iter().any(|r| name.strip_prefix(r).is_some_and(|rest| rest.starts_with('.')));
    if is(NEW) && new == Some("0") {
        return Some("BEER_REPLACE_NEW=0");
    }
    if is(MESH_EXTRA) && mesh_extra != Some("1") {
        return Some("off unless BEER_REPLACE_MESH_EXTRA=1");
    }
    None
}

/// Whether `name` (`<hash>.<stage>.<extension>`) belongs to a retired replacement.
fn retired(name: &str) -> bool {
    RETIRED.iter().any(|r| name.strip_prefix(r).is_some_and(|rest| rest.starts_with('.')))
}

/// Whether the steadier version of a program is read where the folder has
/// one (`<hash>.<stage>.steady.dxil`, [`steady_names`]): on unless
/// `BEER_GI_STEADY=0`. The one such program is the temporal resolve of the
/// indirect light, compiled with a history floor and a neighbour average for
/// pixels with next to no history: no grainy flicker in the shade beside
/// vehicles. The files in use are in the replacements' identity, so the
/// switch itself is runtime-only.
fn steady_gi() -> bool {
    std::env::var("BEER_GI_STEADY").map_or(true, |v| v.trim() != "0")
}

/// The files of `paths` with their names: with `steady` on, a program's
/// `<hash>.<stage>[.direct].steady.<ext>` file under its name without
/// `.steady`, in place of the file of that name; with it off, left out.
fn steady_names(paths: Vec<PathBuf>, steady: bool) -> Vec<(PathBuf, String)> {
    let named: Vec<(PathBuf, String)> = paths
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name().and_then(|n| n.to_str())?.to_owned();
            Some((p, name))
        })
        .collect();
    let plain = |name: &str| name.split_once(".steady.").map(|(head, tail)| format!("{head}.{tail}"));
    let replaced: Vec<String> =
        if steady { named.iter().filter_map(|(_, n)| plain(n)).collect() } else { Vec::new() };
    named
        .into_iter()
        .filter_map(|(path, name)| match plain(&name) {
            Some(plain) => steady.then_some((path, plain)),
            None => (!replaced.contains(&name)).then_some((path, name)),
        })
        .collect()
}

/// The files of the folder to read, each with the name it is read by: the
/// steadier versions as [`steady_names`] picks them; with `direct`
/// (`BEER_DIRECT_BINDINGS`), a program's `<hash>.<stage>.direct.*` files
/// under their names without `.direct`, in place of its other files when it
/// has a `.direct.dxil`; without, those files and the sidecars of direct
/// bindings ([`SIDECARS`]) are left out.
fn read_names(paths: Vec<PathBuf>, direct: bool) -> Vec<(PathBuf, String)> {
    let named = steady_names(paths, steady_gi());
    // `<hash>.<stage>` and the rest of a `.direct.` name.
    let split_direct = |name: &str| -> Option<(String, String)> {
        let (hash, rest) = name.split_once('.')?;
        let (stage, rest) = rest.split_once('.')?;
        let rest = rest.strip_prefix("direct.")?;
        Some((format!("{hash}.{stage}"), rest.to_owned()))
    };
    let stem = |name: &str| -> Option<String> {
        let (hash, rest) = name.split_once('.')?;
        let (stage, _) = rest.split_once('.')?;
        Some(format!("{hash}.{stage}"))
    };
    let with_direct: Vec<String> = if direct {
        named
            .iter()
            .filter_map(|(_, n)| split_direct(n).filter(|(_, rest)| rest == "dxil").map(|(stem, _)| stem))
            .collect()
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for (path, name) in named {
        if let Some((stem, rest)) = split_direct(&name) {
            if direct {
                out.push((path, format!("{stem}.{rest}")));
            }
            continue;
        }
        let sidecar = name.rsplit_once('.').is_some_and(|(_, e)| SIDECARS.contains(&e));
        if sidecar && !direct {
            continue;
        }
        if stem(&name).is_some_and(|s| with_direct.contains(&s)) {
            continue;
        }
        out.push((path, name));
    }
    out
}

fn read(dir: &Path) -> Result<HashMap<ReplacementKey, File>, String> {
    let mut files = HashMap::new();
    let mut refused = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("the replacement shaders' folder {} cannot be read: {e}", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    paths.sort();
    let direct = beer_shader::emit::direct_bindings();
    let named = read_names(paths, direct);
    let ext_is = |name: &str, ext: &str| name.rsplit_once('.').is_some_and(|(_, e)| e == ext);
    let (declarations, named): (Vec<(PathBuf, String)>, Vec<(PathBuf, String)>) =
        named.into_iter().partition(|(_, n)| ext_is(n, "views"));
    let (interfaces, named): (Vec<(PathBuf, String)>, Vec<(PathBuf, String)>) =
        named.into_iter().partition(|(_, n)| ext_is(n, "interface"));
    let (sidecars, named): (Vec<(PathBuf, String)>, Vec<(PathBuf, String)>) =
        named.into_iter().partition(|(_, n)| SIDECARS.iter().any(|e| ext_is(n, e)));
    for (path, name) in named {
        // The HDR tone mapper's, read only with it on (`hdr_files`).
        if name.ends_with(HDR_SUFFIX) {
            continue;
        }
        if retired(&name) {
            tracing::info!(file = %path.display(), "shader replacement {name} is retired; the translation is used");
            continue;
        }
        if let Some(why) = held(&name) {
            tracing::debug!(file = %path.display(), "shader replacement {name} is held back ({why}); the translation is used");
            continue;
        }
        match load(&path, &name) {
            Ok((key, file)) => {
                files.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    for (path, name) in declarations {
        let declared = key(&name, ".views").ok_or_else(|| {
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.views".to_owned()
        });
        let declared = declared.and_then(|(hash, stage, _)| {
            let key = (hash, stage);
            if !files.contains_key(&key) {
                return Err(format!(
                    "a declaration of structure views with no usable {}.{}.dxil beside it",
                    key.0, key.1
                ));
            }
            let views = views(&path);
            match views {
                Ok((views, heap)) => {
                    let file = files.get_mut(&key).expect("checked above");
                    file.views = views;
                    file.heap = heap;
                    Ok(())
                }
                Err(why) => {
                    // The container was written to trace these views: without them it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    Err(format!("{why}; the replacement {name} beside it is not used"))
                }
            }
        });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    for (path, name) in interfaces {
        let declared = key(&name, ".interface")
            .ok_or_else(|| "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.interface".to_owned())
            .and_then(|(hash, stage, _)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("an interface with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let interface = read_interface(&path)?;
                files.get_mut(&key).expect("checked above").interface = Some(interface);
                Ok(())
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement interface refused: {why}");
        }
    }
    for (path, name) in sidecars {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        let declared = key(&name, &format!(".{ext}"))
            .ok_or_else(|| format!("not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.{ext}"))
            .and_then(|(hash, stage, kind)| {
                let key = (hash, stage);
                if !files.contains_key(&key) {
                    return Err(format!("a .{ext} declaration with no usable {}.{}.dxil beside it", key.0, key.1));
                }
                let read = std::fs::read_to_string(&path).map_err(|e| format!("unreadable: {e}")).and_then(|text| {
                    let file = files.get_mut(&key).expect("checked above");
                    match ext {
                        "cbvs" => file.cbvs = cbvs_of(&text)?,
                        "srvs" => {
                            let (shift, srvs) = srvs_of(&text)?;
                            (file.srv_shift_dword, file.srvs) = (Some(shift), srvs);
                        }
                        "tsrvs" => (file.tsrv_shift_dword, file.tsrvs) = tsrvs_of(&text)?,
                        _ if matches!(kind, ShaderKind::Compute | ShaderKind::Pixel) => file.tuavs = tuavs_of(&text)?,
                        _ => return Err("table UAVs are for compute and pixel programs".to_owned()),
                    }
                    Ok(())
                });
                read.map_err(|why| {
                    // Its code binds what the sidecar says: without it, it is not used.
                    let name = files.remove(&key).map(|f| f.path.display().to_string()).unwrap_or_default();
                    format!("{why}; the replacement {name} beside it is not used")
                })
            });
        if let Err(why) = declared {
            refused += 1;
            tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
        }
    }
    if direct {
        files.retain(|_, file| {
            let stem = file.path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".direct.dxil"));
            let shipped = stem.and_then(|stem| DIRECT_SHIPPED.iter().find(|(s, _)| *s == stem)).map(|(_, sidecars)| sidecars);
            let Err(why) = file.validate_sidecars(shipped) else { return true };
            refused += 1;
            tracing::warn!(
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used (install the release's shader-replace \
                 folder whole)"
            );
            false
        });
    }
    REFUSED.fetch_add(refused, Relaxed);
    tracing::info!(
        folder = %dir.display(),
        usable = files.len(),
        with_structure_views = files.values().filter(|f| !f.views.is_empty()).count(),
        with_interface = files.values().filter(|f| f.interface.is_some()).count(),
        binding_directly = files.values().filter(|f| f.binds_directly()).count(),
        refused,
        "shader replacements: folder read"
    );
    Ok(files)
}

/// The (hash, stage name, stage) a file of the folder is for, by its name:
/// `<16 lower-case hex digits>.<stage><suffix>`.
fn key(name: &str, suffix: &str) -> Option<(ReplacementHash, &'static str, ShaderKind)> {
    let (hash, stage) = name.strip_suffix(suffix)?.split_once('.')?;
    let hash = ReplacementHash::parse(hash)?;
    STAGES.iter().find(|s| s.0 == stage).map(|s| (hash, s.0, s.1))
}

/// The structure views a `.views` file declares: one per line, `<k> <root
/// parameter> <dword>` (decimal; `#` begins a comment), `k` below
/// `RTAS_VIEWS` and each at most once, the dword a multiple of 8 (a view
/// descriptor is 32 bytes), optionally followed by the word `positions`
/// ([`View`]); and a line `heap` for a replacement that also picks
/// structures from the view heap. Whether it has that line.
fn views(path: &Path) -> Result<(Vec<View>, bool), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut views: Vec<View> = Vec::new();
    let mut heap = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        if line == "heap" {
            heap = true;
            continue;
        }
        let bad =
            |what: &str| format!("line {}: {what} (a line is `<k> <root parameter> <dword>` [positions])", n + 1);
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let positions = words.len() == 4 && words[3] == "positions";
        if positions {
            words.pop();
        }
        let words: Vec<u32> = words
            .into_iter()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| bad("not three decimal numbers"))?;
        let &[k, slot, dword] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        if k >= u32::from(RTAS_VIEWS) {
            return Err(bad(&format!("structure view {k}: there are {RTAS_VIEWS} (t{SLOT_RTAS}..)")));
        }
        let slot = u8::try_from(slot).map_err(|_| bad(&format!("root parameter {slot}")))?;
        if dword % 8 != 0 {
            return Err(bad(&format!("dword {dword} is not the start of a descriptor (a multiple of 8)")));
        }
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(bad(&format!("structure view {k} declared twice")));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    if views.is_empty() {
        return Err("it declares no structure view".to_owned());
    }
    Ok((views, heap))
}

/// One line of a sidecar without its comment (`#`), with its number from 1;
/// empty lines left out.
fn sidecar_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .enumerate()
        .map(|(n, line)| (n + 1, line.split('#').next().unwrap_or_default().trim()))
        .filter(|(_, line)| !line.is_empty())
}

/// What a `.cbvs` file declares: one line per constant view,
/// `<b register> <table root parameter> <table entry>` (decimal), the
/// register from `PROMOTED_CBV_BASE` and each at most once.
fn cbvs_of(text: &str) -> Result<Vec<(u8, u8, u32)>, String> {
    let mut out: Vec<(u8, u8, u32)> = Vec::new();
    for (n, line) in sidecar_lines(text) {
        let bad = |what: &str| format!("line {n}: {what} (`<b register> <table root parameter> <entry>`)");
        let words: Vec<u32> =
            line.split_whitespace().map(str::parse).collect::<Result<_, _>>().map_err(|_| bad("not decimal numbers"))?;
        let &[reg, slot, entry] = words.as_slice() else {
            return Err(bad("not three numbers"));
        };
        let reg = u8::try_from(reg)
            .ok()
            .filter(|&r| r >= beer_shader::emit::PROMOTED_CBV_BASE)
            .ok_or_else(|| bad("a register below the direct constant views'"))?;
        let slot = u8::try_from(slot).map_err(|_| bad("a root parameter past 255"))?;
        if out.iter().any(|v| v.0 == reg) {
            return Err(bad(&format!("b{reg} declared twice")));
        }
        out.push((reg, slot, entry));
    }
    if out.is_empty() {
        return Err("it declares no constant view".to_owned());
    }
    Ok(out)
}

/// A `shift <dword>` line's dword (below 32), or None for another line.
fn shift_line(parts: &[&str], bad: impl Fn(&str) -> String) -> Result<Option<u32>, String> {
    let ["shift", dword] = parts else { return Ok(None) };
    let dword: u32 = dword.parse().map_err(|_| bad("a shift dword that is not a decimal number"))?;
    if dword >= 32 {
        return Err(bad("a shift dword past 31"));
    }
    Ok(Some(dword))
}

/// What a `.srvs` file declares: `shift <user-data dword>` once (the dword
/// of the views' 2-bit shifts), and one line per raw view, `<t register>
/// <table root parameter> <table entry> <most bytes read>` (decimal), the
/// register one of the 16 from `PROMOTED_SRV_BASE`, the bytes 16 to 65536.
fn srvs_of(text: &str) -> Result<(u32, Vec<(u8, u8, u32, u32)>), String> {
    let mut shift = None;
    let mut out: Vec<(u8, u8, u32, u32)> = Vec::new();
    for (n, line) in sidecar_lines(text) {
        let bad = |what: &str| {
            format!("line {n}: {what} (`shift <dword>` or `<t register> <table root parameter> <entry> <bytes>`)")
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let Some(dword) = shift_line(&parts, bad)? {
            if shift.replace(dword).is_some() {
                return Err(bad("the shift dword declared twice"));
            }
            continue;
        }
        let words: Vec<u32> =
            parts.into_iter().map(str::parse).collect::<Result<_, _>>().map_err(|_| bad("not decimal numbers"))?;
        let &[reg, slot, entry, bytes] = words.as_slice() else {
            return Err(bad("not four numbers"));
        };
        let base = beer_shader::emit::PROMOTED_SRV_BASE;
        let reg = u8::try_from(reg)
            .ok()
            .filter(|&r| r >= base && r < base + 16 && r < SLOT_RTAS)
            .ok_or_else(|| bad("a register outside the direct raw views'"))?;
        let slot = u8::try_from(slot).map_err(|_| bad("a root parameter past 255"))?;
        if !(16..=0x1_0000).contains(&bytes) {
            return Err(bad("bytes read outside 16 to 65536"));
        }
        if out.iter().any(|v| v.0 == reg) {
            return Err(bad(&format!("t{reg} declared twice")));
        }
        out.push((reg, slot, entry, bytes));
    }
    if out.is_empty() {
        return Err("it declares no raw view".to_owned());
    }
    let shift = shift.ok_or("it has no `shift <dword>` line")?;
    Ok((shift, out))
}

/// A view shape of a sidecar: its DXIL resource kind, with 0x80 for an
/// unsigned view; `raw`, `buf` and `texcube` only for views read.
fn shape_of(word: &str, writable: bool) -> Option<u8> {
    let shape = match word {
        "raw" if !writable => 11,
        "buf" if !writable => 10,
        "bufu" if !writable => 10 | 0x80,
        "texcube" if !writable => 5,
        "tex1d" => 1,
        "tex1du" => 1 | 0x80,
        "tex2d" => 2,
        "tex2du" => 2 | 0x80,
        "tex3d" => 4,
        "tex3du" => 4 | 0x80,
        "tex1darray" => 6,
        "tex2darray" => 7,
        "tex2darrayu" => 7 | 0x80,
        _ => return None,
    };
    Some(shape)
}

/// What a `.tsrvs` file declares: `shift <dword>` at most once (as
/// `.srvs`; for raw views when there is no `.srvs`), and one line per view,
/// `<t register> <table root parameter> <table entry> <shape>`
/// ([`shape_of`]), in `space2`; a raw view's register below 16.
fn tsrvs_of(text: &str) -> Result<(Option<u32>, Vec<(u8, u8, u32, u8)>), String> {
    let mut shift = None;
    let mut out: Vec<(u8, u8, u32, u8)> = Vec::new();
    for (n, line) in sidecar_lines(text) {
        let bad = |what: &str| {
            format!("line {n}: {what} (`shift <dword>` or `<t register> <table root parameter> <entry> <shape>`)")
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        if let Some(dword) = shift_line(&parts, bad)? {
            if shift.replace(dword).is_some() {
                return Err(bad("the shift dword declared twice"));
            }
            continue;
        }
        let &[reg, slot, entry, shape] = parts.as_slice() else {
            return Err(bad("not four words"));
        };
        let reg: u8 = reg.parse().map_err(|_| bad("a register past 255"))?;
        let slot: u8 = slot.parse().map_err(|_| bad("a root parameter past 255"))?;
        let entry: u32 = entry.parse().map_err(|_| bad("an entry that is not a number"))?;
        let shape = shape_of(shape, false).ok_or_else(|| bad("an unknown shape"))?;
        if shape == 11 && reg >= 16 {
            return Err(bad("a raw view's register past 15"));
        }
        if out.iter().any(|v| v.0 == reg) {
            return Err(bad(&format!("t{reg} space2 declared twice")));
        }
        out.push((reg, slot, entry, shape));
    }
    if out.is_empty() {
        return Err("it declares no table view".to_owned());
    }
    Ok((shift, out))
}

/// The most writable views a `.tuavs` file declares.
const MOST_TABLE_UAVS: usize = 16;

/// What a `.tuavs` file declares: one line per writable texture view,
/// `<u register> <table root parameter> <table entry> <shape>`
/// ([`shape_of`]), in `space2`.
fn tuavs_of(text: &str) -> Result<Vec<(u8, u8, u32, u8)>, String> {
    let mut out: Vec<(u8, u8, u32, u8)> = Vec::new();
    for (n, line) in sidecar_lines(text) {
        let bad = |what: &str| format!("line {n}: {what} (`<u register> <table root parameter> <entry> <shape>`)");
        let parts: Vec<&str> = line.split_whitespace().collect();
        let &[reg, slot, entry, shape] = parts.as_slice() else {
            return Err(bad("not four words"));
        };
        let reg: u8 = reg.parse().map_err(|_| bad("a register past 255"))?;
        let slot: u8 = slot.parse().map_err(|_| bad("a root parameter past 255"))?;
        let entry: u32 = entry.parse().map_err(|_| bad("an entry that is not a number"))?;
        let shape = shape_of(shape, true).ok_or_else(|| bad("an unknown shape of a writable view"))?;
        if out.iter().any(|v| v.0 == reg) {
            return Err(bad(&format!("u{reg} space2 declared twice")));
        }
        out.push((reg, slot, entry, shape));
    }
    if out.is_empty() {
        return Err("it declares no writable view".to_owned());
    }
    if out.len() > MOST_TABLE_UAVS {
        return Err(format!("it declares {} writable views, more than {MOST_TABLE_UAVS}", out.len()));
    }
    Ok(out)
}

/// What an `.interface` file declares ([`Interface`]).
fn read_interface(path: &Path) -> Result<Interface, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("unreadable: {e}"))?;
    let mut f = Interface::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["user", index, "group-base"] => {
                let index = index.parse().map_err(|_| bad("not a decimal user-data dword"))?;
                if f.group_base.replace(index).is_some() {
                    return Err(bad("the group base declared twice"));
                }
            }
            ["strides"] => f.strides = true,
            ["sampler", at, w @ ..] if (4..=5).contains(&w.len()) => {
                let at: usize = at.parse().map_err(|_| bad("not a decimal sampler number"))?;
                if at != f.samplers.len() {
                    return Err(bad(&format!("sampler {at} where s{} comes next", f.samplers.len())));
                }
                let compare = match w.get(4) {
                    None => false,
                    Some(&"compare") => true,
                    Some(_) => return Err(bad("the word after the sampler's four is not `compare`")),
                };
                let mut words = [0u32; 4];
                for (k, word) in w[..4].iter().enumerate() {
                    words[k] = u32::from_str_radix(word.trim_start_matches("0x"), 16)
                        .map_err(|_| bad("a sampler word that is not hex"))?;
                }
                f.samplers.push((words, compare));
            }
            _ => {
                return Err(bad(
                    "not `user <index> group-base`, `strides` or `sampler <n> <four hex words> [compare]`",
                ));
            }
        }
    }
    Ok(f)
}

/// A file of the folder: its key (hash, stage) and contents, or why it is
/// refused.
fn load(path: &Path, name: &str) -> Result<(ReplacementKey, File), String> {
    load_as(path, name, ".dxil")
}

/// [`load`] for a file named `<hash>.<stage><suffix>`.
fn load_as(path: &Path, name: &str, suffix: &str) -> Result<(ReplacementKey, File), String> {
    let Some((hash, stage, kind)) = key(name, suffix) else {
        return Err(
            "not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh>.dxil (or .views, a declaration)".to_owned()
        );
    };
    let mut bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    if c.size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), c.size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = bindings(&c)?;
    let digest = beer_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let file = File {
        path: path.to_owned(),
        bytes,
        digest_set,
        bindings,
        views: Vec::new(),
        heap: false,
        cbvs: Vec::new(),
        srvs: Vec::new(),
        srv_shift_dword: None,
        tsrvs: Vec::new(),
        tsrv_shift_dword: None,
        tuavs: Vec::new(),
        interface: None,
    };
    Ok(((hash, stage), file))
}

/// The resources a container binds by register (`PSV0`: the runtime
/// info's size and the info, the resource count, the record size, the
/// records, each starting type, space, lower and upper register, from
/// version 1 (24-byte records) then the resource kind and flags).
fn bindings(c: &Container) -> Result<Vec<Binding>, String> {
    let psv = c.part(FourCC::PSV0).ok_or("no PSV0 part: its bindings cannot be checked")?.data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                resource_kind: if stride >= 24 { Some(word(at + 16)?) } else { None },
            })
        })
        .collect()
}

/// Whether the host's root signature declares register `register` of
/// binding `b`'s kind for a stage translated as `host`
/// (`pipeline::host::HostPipeline::new`): user data as root constants at
/// `b0 space0`, root views at `b/t/u<root parameter> space1` (SRVs and UAVs
/// are raw views or, the layer's own, root descriptors), immediate samplers
/// at `s<n> space0`. A structure binds only at a host structure's slot
/// (`t<SLOT_RTAS + k>`), and nothing else does.
fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    if layer_constants_binding(b) {
        return register == crate::tonemap::LAYER_CONSTANTS_REGISTER;
    }
    // A view of a table bound directly (`BEER_DIRECT_BINDINGS`), at its register.
    let table = |entries: &[(u8, u8, u32, u8)]| {
        b.space == beer_shader::emit::PROMOTED_TABLE_SRV_SPACE
            && u8::try_from(register).is_ok_and(|r| entries.iter().any(|&(t, _, _, shape)| t == r && b.matches_shape(shape)))
    };
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs)
        }
        3 => table(&host.promoted.table_srvs),
        4 => {
            (root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_rtas_slot) == b.structure())
                || table(&host.promoted.table_srvs)
        }
        6 => table(&host.promoted.table_uavs),
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// Whether `b` is the layer's constants (`b13 space50`, `crate::tonemap`),
/// which the host adds to the pipeline of a replacement that binds them.
fn layer_constants_binding(b: &Binding) -> bool {
    b.kind == 2 && b.space == crate::tonemap::LAYER_CONSTANTS_SPACE
}

/// Whether the replacement in use for program `hash` binds the layer's
/// constants (`crate::tonemap`): its pipelines get them as a root parameter.
pub fn layer_constants(hash: &str) -> bool {
    LAYER_ANY.load(Relaxed)
        && ReplacementHash::parse(hash)
            .is_some_and(|hash| LAYER.lock().unwrap_or_else(|e| e.into_inner()).contains(&hash))
}

/// What the host declares for a stage translated as `host`, for the log.
fn interface(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().partition(|&&s| is_rtas_slot(s));
    format!(
        "user data b0 space0 {} dwords [dword:root parameter/type/dword {user}]; root CBVs b space1 [{}]; raw SRVs t \
         space1 [{}]; structures t space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

/// The declared structure views, for the log: `t<slot>=<root parameter>/<dword>`, and
/// `+positions` for one declared with them.
fn views_text(views: &[View]) -> String {
    if views.is_empty() {
        return "none declared".to_owned();
    }
    let positions = |v: &View| {
        if v.positions {
            format!("+positions(u{},u{})", crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL)
        } else {
            String::new()
        }
    };
    views
        .iter()
        .map(|v| format!("t{}={}/{}{}", SLOT_RTAS + v.k, v.slot, v.dword, positions(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a container binds the positions' pool (`u<SLOT_POOL> space1`).
fn reads_positions(file: &File) -> bool {
    file.bindings.iter().any(|b| {
        b.kind == 7 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(crate::rt::SLOT_POOL))
    })
}

/// vkd3d-proton's hash of a shader (`vkd3d_shader_hash`, FNV-1 over the
/// bytes): the name of its dumps (`VKD3D_SHADER_DUMP_PATH`).
fn fnv1(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| h.wrapping_mul(0x0000_0100_0000_01b3) ^ u64::from(b))
}

/// `host` with the structure views `views` declared as the translation of a
/// substituted walk declares them (`emit::sites`): root SRV `SLOT_RTAS + k`,
/// and a user-data dword of kind `USER_RTAS + k` naming the view's table and
/// dword, at the first dword after the translation's last (so the root
/// constants, `user_data_dwords`, cover it). A view the translation already
/// declares must be declared at the same place; why not otherwise.
fn with_views(host: &HostShader, views: &[View]) -> Result<HostShader, String> {
    let mut with = host.clone();
    for v in views {
        let root = RootType::Other(USER_RTAS + u32::from(v.k));
        if let Some(u) = host.user_data.iter().find(|u| u.root == root) {
            if (u.slot, u.dword) != (v.slot, v.dword) {
                return Err(format!(
                    "it declares structure view {} at root parameter {} dword {}, the translation at root parameter {} \
                     dword {}",
                    v.k, v.slot, v.dword, u.slot, u.dword
                ));
            }
        } else {
            let index = with.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            with.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
        let slot = SLOT_RTAS + v.k;
        if !with.root_srvs.contains(&slot) {
            with.root_srvs.push(slot);
        }
        if v.positions {
            for slot in [crate::rt::SLOT_INSTANCES + v.k, crate::rt::SLOT_POOL, SLOT_RT_COUNTS] {
                if !with.root_uavs.contains(&slot) {
                    with.root_uavs.push(slot);
                }
            }
        }
    }
    Ok(with)
}

/// Puts the replacement for program `hash` of `stage`, if the folder has a
/// usable one, in place of `host`'s code, with the structure views it
/// declares added to the interface. The file's path when it did.
/// The tiled shadow cascades' program, whose replacement as built here is a
/// large flat program.
const CASCADES: &str = "191ecaed66eea3b1";
/// The most bytes of its replacement NVIDIA's compiler takes on an RTX 50
/// card with a 616 to 620 driver; past it the compiler runs out of memory.
const CASCADES_COMPACT_MOST: usize = 80_000;

/// Whether the cascades' replacement of `bytes` would run the compiler out
/// of memory: an RTX 50 card, a driver from 616.00 to 620.99, and a
/// replacement past [`CASCADES_COMPACT_MOST`]; never when `forced`.
fn cascades_compiler_risk(bytes: usize, driver: Option<u32>, rtx50: bool, forced: bool) -> bool {
    !forced && rtx50 && driver.is_some_and(|v| (61600..62100).contains(&v)) && bytes > CASCADES_COMPACT_MOST
}

/// [`cascades_compiler_risk`] for this card; `BEER_NVIDIA_SHADOW_REPLACE=1`
/// uses the replacement anyway.
fn cascades_refused(hash: &str, stage: &str, bytes: usize) -> bool {
    if stage != "compute" || hash != CASCADES {
        return false;
    }
    let Some(host) = crate::host::host_if_made() else { return false };
    let forced = std::env::var("BEER_NVIDIA_SHADOW_REPLACE").is_ok_and(|v| v.trim() == "1");
    let driver = host.nvidia_driver_version();
    let refused = cascades_compiler_risk(bytes, driver, host.is_nvidia_blackwell(), forced);
    if refused {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                hash,
                driver = driver.map(|v| format!("{}.{:02}", v / 100, v % 100)),
                "shader replacement not used on an RTX 50 card with a 616-620 driver: its compiler runs out of \
                 memory on this program; the translation is used (BEER_NVIDIA_SHADOW_REPLACE=1 uses it anyway)"
            );
        });
    }
    refused
}

pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let file = file(hash, stage)?;
    if cascades_refused(hash, stage, file.bytes.len()) {
        REFUSED.fetch_add(1, Relaxed);
        return None;
    }
    let mut with = match with_views(host, &file.views) {
        Ok(with) => with,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            tracing::warn!(
                hash,
                stage,
                file = %file.path.display(),
                "shader replacement refused: {why}; the translation is used"
            );
            return None;
        }
    };
    if let Err(why) = with_direct(&mut with, file) {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}; the translation is used");
        return None;
    }
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(&with, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: it binds {b}, which the host does not declare for this program (it \
             declares: {}); the translation is used",
            interface(&with)
        );
        return None;
    }
    *host = with;
    host.dxil = file.bytes.clone();
    // The replacement's own code says how it reads its views: no place is
    // shown an unsigned twin for it (`crate::halves`).
    host.half_views.clear();
    host.half_accesses = 0;
    // And it takes every entry of its tables as a view's slot alone: none
    // is named by its bytes' place for it
    // (`beer_shader::emit::BYTES_IN_HEAP`).
    host.slot_views = host
        .user_data
        .iter()
        .filter(|u| u.root == RootType::Table)
        .map(|u| (u.slot, beer_shader::emit::EVERY_ENTRY))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // (nor are the translation's meetings its)
    host.lds_meetings = [0; 2];
    REPLACED.fetch_add(1, Relaxed);
    if file.bindings.iter().any(layer_constants_binding) {
        let hash = ReplacementHash::parse(hash).expect("file validated the replacement hash");
        let mut layer = LAYER.lock().unwrap_or_else(|e| e.into_inner());
        if !layer.contains(&hash) {
            layer.push(hash);
        }
        LAYER_ANY.store(true, Relaxed);
    }
    if file.heap {
        let hash = ReplacementHash::parse(hash).expect("file validated the replacement hash");
        let mut heap = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        if !heap.contains(&hash) {
            heap.push(hash);
        }
    }
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        size = file.bytes.len(),
        blake3 = %&blake3::hash(&file.bytes).to_hex()[..16],
        vkd3d_hash = format_args!("{:016x}", fnv1(&file.bytes)),
        digest = if file.digest_set { "set (the file's did not match)" } else { "kept" },
        structure_views = %views_text(&file.views),
        heap_structures = file.heap,
        positions = if reads_positions(file) { "read" } else { "not read" },
        interface = %interface(host),
        "shader replaced"
    );
    Some(&file.path)
}

/// The interface of a replacement `file` for a translation `with` when
/// either binds views of their tables directly (`BEER_DIRECT_BINDINGS`;
/// unchanged otherwise): the translation's direct bindings taken back to
/// the tables (`t<SLOT_TABLES>`, `t<SLOT_SHIFTS>`) and the file's own, by
/// its sidecars, put in their place.
fn with_direct(with: &mut HostShader, file: &File) -> Result<(), String> {
    use beer_shader::emit::{PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, Promoted, USER_PROMOTED_SRV_SHIFTS};
    let had = std::mem::take(&mut with.promoted);
    if had == Promoted::default() && !file.binds_directly() {
        return Ok(());
    }
    let mut back_to_tables = false;
    if !had.cbvs.is_empty() {
        with.root_cbvs.retain(|&s| s < PROMOTED_CBV_BASE);
        back_to_tables = true;
    }
    if !had.srvs.is_empty() || !had.table_srvs.is_empty() || had.packed_shifts {
        with.root_srvs.retain(|&s| !(PROMOTED_SRV_BASE..SLOT_RTAS).contains(&s));
        with.user_data.retain(|u| u.root != RootType::Other(USER_PROMOTED_SRV_SHIFTS));
        back_to_tables = true;
    }
    if back_to_tables || had.any() {
        for slot in [SLOT_TABLES, SLOT_SHIFTS] {
            if !with.root_srvs.contains(&slot) {
                with.root_srvs.push(slot);
            }
        }
    }
    // The tables and shifts the file's code reads: no other.
    let binds = |slot: u8| {
        file.bindings
            .iter()
            .any(|b| b.kind == 4 && b.space == ROOT_CBV_SPACE && (b.lower..=b.upper).contains(&u32::from(slot)))
    };
    with.root_srvs.retain(|&s| !(s == SLOT_TABLES || s == SLOT_SHIFTS) || binds(s));
    for &(reg, slot, entry) in &file.cbvs {
        if !with.root_cbvs.contains(&reg) {
            with.root_cbvs.push(reg);
        }
        with.promoted.cbvs.push((reg, slot, entry));
    }
    if !file.srvs.is_empty() || file.tsrvs.iter().any(|t| t.3 == 11) {
        let dword = file.srv_shift_dword.or(file.tsrv_shift_dword).ok_or("raw views without a shift dword")?;
        if with.user_data.iter().any(|u| u.index == dword) {
            return Err(format!("the shift dword {dword} of its sidecars is a user-data dword the program reads"));
        }
        with.user_data.push(UserData { index: dword, slot: 0, root: RootType::Other(USER_PROMOTED_SRV_SHIFTS), dword: 0 });
    }
    for &(reg, slot, entry, bytes) in &file.srvs {
        if !with.root_srvs.contains(&reg) {
            with.root_srvs.push(reg);
        }
        with.promoted.srvs.push((reg, slot, entry, bytes));
    }
    with.promoted.table_srvs.extend_from_slice(&file.tsrvs);
    with.promoted.table_uavs.extend_from_slice(&file.tuavs);
    Ok(())
}

/// Whether the folder has a usable replacement for program `hash` of `stage`.
pub fn has(hash: &str, stage: &str) -> bool {
    file(hash, stage).is_some()
}

/// Program `hash` of `stage` does not translate: said if the folder has a
/// replacement for it, which then is not used.
pub fn untranslated(hash: &str, stage: &str) {
    let Some(file) = file(hash, stage) else {
        return;
    };
    if file.interface.is_some() {
        // Its interface from the layout was refused: said there.
        return;
    }
    UNTRANSLATED.fetch_add(1, Relaxed);
    tracing::warn!(
        hash,
        stage,
        file = %file.path.display(),
        "shader replacement not used: the program does not translate, and its binding interface comes from the \
         translation"
    );
}

/// For program `hash` of `stage`, which does not translate, the interface
/// its replacement's `.interface` file asks for, if the folder has both: what
/// [`apply`] then puts the replacement in. Made from the console layout
/// `native`, as the translation binds the same parameters:
/// - user data for each `Constants` and `Table` parameter: dword `d` of the
///   parameter at index `user_data + d` (a parameter's ranges share it);
/// - the table lists `t<SLOT_TABLES>` when a table holds views;
/// - root descriptors (`Descriptor` parameters) as root views `b`, `t` or
///   `u<root parameter> space1` by the kind the used-resource list gives (a
///   root UAV gets no bias dword: the replacement reads it from its start);
/// - what the file adds ([`Interface`]).
///
/// A program with a spilled user-data table is refused (its parameters'
/// dwords are not where the layout says), as is a layout parameter of another
/// kind.
pub fn without_translation(hash: &str, stage: &str, native: &NativeProgram) -> Option<HostShader> {
    let file = file(hash, stage)?;
    let f = file.interface.as_ref()?;
    let refuse = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(hash, stage, file = %file.path.display(), "shader replacement refused: {why}");
        None
    };
    if beer_shader::spill::is_spilled(native) {
        return refuse("the program does not translate and has a spilled user-data table".to_owned());
    }
    let mut host = HostShader {
        stage: native.stage,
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
        promoted: Default::default(),
    };
    for p in &native.layout {
        match p.root {
            RootType::Constants | RootType::Table => {
                for dword in 0..p.sgprs.max(1) {
                    let index = u32::from(p.user_data) + dword;
                    if !host.user_data.iter().any(|u| u.index == index) {
                        host.user_data.push(UserData { index, slot: p.slot, root: p.root, dword });
                    }
                }
            }
            RootType::Descriptor => {
                let kinds: Vec<ResourceType> =
                    native.used.iter().filter(|u| u.slot == p.slot && u.root == p.root).map(|u| u.kind).collect();
                let list = match kinds.first() {
                    Some(ResourceType::Cbv) => &mut host.root_cbvs,
                    Some(ResourceType::Srv) => &mut host.root_srvs,
                    Some(ResourceType::Uav) => &mut host.root_uavs,
                    _ => return refuse(format!("root descriptor parameter {} is read as {kinds:?}", p.slot)),
                };
                if !list.contains(&p.slot) {
                    list.push(p.slot);
                }
            }
            RootType::ImmediateSampler | RootType::ResourceHeap | RootType::SamplerHeap => {}
            RootType::Other(n) => return refuse(format!("a layout parameter of kind {n}")),
        }
    }
    let views_in_tables =
        native.used.iter().any(|u| u.root == RootType::Table && !matches!(u.kind, ResourceType::Sampler));
    if views_in_tables {
        host.root_srvs.push(SLOT_TABLES);
    }
    if f.strides {
        host.root_srvs.push(SLOT_STRIDES);
    }
    // The bytes each raw buffer view of the heap begins early by, as the
    // translation binds them for a program that reads views from tables or
    // the heap.
    if views_in_tables || f.strides {
        host.root_srvs.push(SLOT_SHIFTS);
    }
    if let Some(index) = f.group_base {
        if host.user_data.iter().any(|u| u.index == index) {
            return refuse(format!("user-data dword {index} is the layout's and the group base's"));
        }
        host.user_data.push(UserData { index, slot: 0, root: RootType::Other(USER_GROUP_BASE), dword: 0 });
    }
    for &(words, compare) in &f.samplers {
        let mut s = StaticSampler::from_words(words);
        if compare {
            s.filter |= 0x80;
        }
        host.samplers.push(words);
        host.static_samplers.push(s);
    }
    host.user_data.sort_by_key(|u| u.index);
    WITHOUT.fetch_add(1, Relaxed);
    tracing::debug!(
        hash,
        stage,
        file = %file.path.display(),
        interface = %interface(&host),
        "shader replacement: the program does not translate, the replacement's interface is made from the console \
         layout and its .interface file"
    );
    Some(host)
}

/// Whether the replacement in use for program `hash` picks structures from
/// the view heap (its `.views` file's `heap` line).
pub fn heap_structures(hash: &str) -> bool {
    ReplacementHash::parse(hash).is_some_and(|hash| HEAP.lock().unwrap_or_else(|e| e.into_inner()).contains(&hash))
}

/// Programs replaced, files refused and files for programs that do not
/// translate (and have no interface of their own), since the start.
pub fn counts() -> [u64; 3] {
    [REPLACED.load(Relaxed), REFUSED.load(Relaxed), UNTRANSLATED.load(Relaxed)]
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let [replaced, refused, untranslated] = counts();
    let without_translation = WITHOUT.load(Relaxed);
    tracing::debug!(
        replaced,
        without_translation,
        refused,
        untranslated,
        "shader replacements since the start: programs replaced, of which without a translation (an interface \
         from the layout), files refused (when the folder was read or at the program's first use), files for \
         programs that do not translate"
    );
}

#[cfg(test)]
mod tests {
    use super::{ReplacementHash, cascades_compiler_risk, held_for, key, retired};
    use super::{Binding, File, ROOT_CBV_SPACE, View};
    use std::path::{Path, PathBuf};

    fn test_file(name: &str) -> File {
        File {
            path: PathBuf::from(name),
            bytes: vec![1],
            digest_set: false,
            bindings: Vec::new(),
            views: Vec::new(),
            heap: false,
            cbvs: Vec::new(),
            srvs: Vec::new(),
            srv_shift_dword: None,
            tsrvs: Vec::new(),
            tsrv_shift_dword: None,
            tuavs: Vec::new(),
            interface: None,
        }
    }

    fn table_binding(kind: u32, dimension: u32) -> Binding {
        Binding { kind, space: beer_shader::emit::PROMOTED_TABLE_SRV_SPACE, lower: 0, upper: 0, resource_kind: Some(dimension) }
    }

    #[test]
    fn direct_files_are_read_only_with_direct_bindings_and_take_the_place_of_the_others() {
        let paths: Vec<PathBuf> = [
            "0000000000000001.compute.dxil",
            "0000000000000001.compute.views",
            "0000000000000001.compute.direct.dxil",
            "0000000000000001.compute.direct.cbvs",
            "0000000000000002.pixel.dxil",
            "0000000000000002.pixel.cbvs",
            "0000000000000003.compute.direct.cbvs",
        ]
        .iter()
        .map(|n| Path::new("folder").join(n))
        .collect();
        let names = |direct| -> Vec<String> { super::read_names(paths.clone(), direct).into_iter().map(|(_, n)| n).collect() };
        // Off: as before the direct files existed, sidecars left out.
        assert_eq!(names(false), ["0000000000000001.compute.dxil", "0000000000000001.compute.views", "0000000000000002.pixel.dxil"]);
        // On: the direct files under the plain names, in place of the program's others.
        assert_eq!(
            names(true),
            [
                "0000000000000001.compute.dxil",
                "0000000000000001.compute.cbvs",
                "0000000000000002.pixel.dxil",
                "0000000000000002.pixel.cbvs",
                "0000000000000003.compute.cbvs",
            ]
        );
        let on = super::read_names(paths.clone(), true);
        assert!(on[0].0.ends_with("0000000000000001.compute.direct.dxil"));
    }

    #[test]
    fn steady_files_take_the_place_of_their_programs_only_when_on() {
        let paths: Vec<PathBuf> = [
            "0000000000000001.compute.dxil",
            "0000000000000001.compute.steady.dxil",
            "0000000000000001.compute.direct.dxil",
            "0000000000000001.compute.direct.steady.dxil",
            "0000000000000001.compute.direct.cbvs",
            "0000000000000002.pixel.dxil",
        ]
        .iter()
        .map(|n| Path::new("folder").join(n))
        .collect();
        let names = |steady| -> Vec<(String, String)> {
            super::steady_names(paths.clone(), steady)
                .into_iter()
                .map(|(p, n)| (p.file_name().unwrap().to_string_lossy().into_owned(), n))
                .collect()
        };
        let pair = |file: &str, name: &str| (file.to_owned(), name.to_owned());
        assert_eq!(
            names(true),
            [
                pair("0000000000000001.compute.steady.dxil", "0000000000000001.compute.dxil"),
                pair("0000000000000001.compute.direct.steady.dxil", "0000000000000001.compute.direct.dxil"),
                pair("0000000000000001.compute.direct.cbvs", "0000000000000001.compute.direct.cbvs"),
                pair("0000000000000002.pixel.dxil", "0000000000000002.pixel.dxil"),
            ]
        );
        assert_eq!(
            names(false),
            [
                pair("0000000000000001.compute.dxil", "0000000000000001.compute.dxil"),
                pair("0000000000000001.compute.direct.dxil", "0000000000000001.compute.direct.dxil"),
                pair("0000000000000001.compute.direct.cbvs", "0000000000000001.compute.direct.cbvs"),
                pair("0000000000000002.pixel.dxil", "0000000000000002.pixel.dxil"),
            ]
        );
    }

    #[test]
    fn sidecars_parse() {
        assert_eq!(super::cbvs_of("# b t e\n128 0 177\n129 1 8 # cam\n"), Ok(vec![(128, 0, 177), (129, 1, 8)]));
        for bad in ["", "# none\n", "127 0 1", "128 0", "128 0 1\n128 1 2", "128 256 1", "b128 0 1"] {
            assert!(super::cbvs_of(bad).is_err(), "{bad:?}");
        }
        assert_eq!(super::srvs_of("shift 7\n128 1 0 96\n129 0 22 512\n"), Ok((7, vec![(128, 1, 0, 96), (129, 0, 22, 512)])));
        for bad in ["128 1 0 96", "shift 7", "shift 32\n128 1 0 96", "shift 7\nshift 6\n128 1 0 96", "shift 7\n144 1 0 96", "shift 7\n128 1 0 8", "shift 7\n128 1 0 65537"] {
            assert!(super::srvs_of(bad).is_err(), "{bad:?}");
        }
        assert_eq!(super::tsrvs_of("0 0 31 raw\n4 0 110 tex2d\n17 0 13 buf\n"), Ok((None, vec![(0, 0, 31, 11), (4, 0, 110, 2), (17, 0, 13, 10)])));
        assert_eq!(super::tsrvs_of("shift 3\n5 0 1 tex2du").map(|t| t.0), Ok(Some(3)));
        for bad in ["", "16 0 1 raw", "0 0 1 tex9d", "0 0 1 tex2d\n0 0 2 tex2d"] {
            assert!(super::tsrvs_of(bad).is_err(), "{bad:?}");
        }
        let text = "# outputs\n0 1 16 tex2d\n1 1 17 tex2du # packed\n\n2 0 3 tex3d\n3 1 20 tex2darray\n";
        assert_eq!(super::tuavs_of(text), Ok(vec![(0, 1, 16, 2), (1, 1, 17, 0x82), (2, 0, 3, 4), (3, 1, 20, 7)]));
        for bad in ["", "# nothing\n", "0 1 16", "0 1 16 raw", "0 1 16 texcube", "0 1 16 buf", "256 1 16 tex2d", "0 1 16 tex2d\n0 1 17 tex2d", "u0 1 16 tex2d"] {
            assert!(super::tuavs_of(bad).is_err(), "{bad:?}");
        }
        let lines = |n: u32| (0..n).map(|k| format!("{k} 1 {k} tex2d\n")).collect::<String>();
        assert_eq!(super::tuavs_of(&lines(16)).map(|v| v.len()), Ok(16));
        assert!(super::tuavs_of(&lines(17)).is_err());
    }

    #[test]
    fn table_view_shapes_must_match_the_code() {
        let mut file = test_file("x.compute.dxil");
        file.bindings = vec![table_binding(3, 10), table_binding(6, 2)];
        file.tsrvs.push((0, 0, 0, 2));
        file.tuavs.push((0, 0, 0, 0x82));
        assert_eq!(file.missing_direct().unwrap().kind, 3);
        file.tsrvs[0].3 = 0x8a;
        assert!(file.missing_direct().is_none());
        file.bindings[0] = table_binding(3, 2);
        assert_eq!(file.missing_direct().unwrap().kind, 3);
        file.tsrvs[0].3 = 2;
        file.tuavs[0].3 = 7;
        assert_eq!(file.missing_direct().unwrap().kind, 6);
        file.tuavs[0].3 = 2;
        file.bindings[0] = table_binding(4, 11);
        assert!(file.missing_direct().is_some());
        file.tsrvs[0].3 = 11;
        assert!(file.missing_direct().is_none());
        // A constant view past the title's needs every register declared.
        let mut file = test_file("x.compute.dxil");
        file.bindings.push(Binding { kind: 2, space: ROOT_CBV_SPACE, lower: 128, upper: 129, resource_kind: None });
        file.cbvs.push((128, 0, 0));
        assert!(file.missing_direct().is_some());
        file.cbvs.push((129, 0, 1));
        assert!(file.missing_direct().is_none());
        // The title's own registers need none.
        let mut file = test_file("x.compute.dxil");
        file.bindings.push(Binding { kind: 4, space: ROOT_CBV_SPACE, lower: 252, upper: 253, resource_kind: Some(11) });
        file.bindings.push(Binding { kind: 2, space: ROOT_CBV_SPACE, lower: 3, upper: 3, resource_kind: None });
        assert!(file.missing_direct().is_none());
        assert!(!file.binds_directly());
    }

    #[test]
    fn raw_view_shifts_cannot_overlap_or_name_different_dwords() {
        let mut file = test_file("x.compute.dxil");
        file.srvs.push((128, 0, 0, 16));
        file.srv_shift_dword = Some(7);
        file.tsrvs.push((15, 0, 1, 11));
        assert!(file.validate_shifts().unwrap_err().contains("same shift bits"));
        file.tsrvs[0].0 = 14;
        assert!(file.validate_shifts().is_ok());
        file.srvs[0].0 = 129;
        assert!(file.validate_shifts().is_err());
        file.tsrvs[0].3 = 2;
        assert!(file.validate_shifts().is_ok());
        file.tsrv_shift_dword = Some(6);
        assert!(file.validate_shifts().unwrap_err().contains("disagree"));
        file.tsrv_shift_dword = Some(7);
        assert!(file.validate_shifts().is_ok());
        file.srvs.clear();
        file.srv_shift_dword = None;
        file.tsrvs[0].3 = 11;
        assert!(file.validate_shifts().is_ok());
        file.tsrv_shift_dword = None;
        assert!(file.validate_shifts().is_err());
    }

    #[test]
    fn shipped_sidecars_parse_and_a_changed_entry_is_caught() {
        for &(stem, ref sidecars) in super::DIRECT_SHIPPED {
            let [cbvs, srvs, tsrvs, tuavs] = sidecars;
            let mut file = test_file(&format!("{stem}.direct.dxil"));
            assert!(file.validate_shipped(sidecars).is_err());
            file.cbvs = super::cbvs_of(cbvs).unwrap();
            let (shift, roots) = super::srvs_of(srvs).unwrap();
            file.srv_shift_dword = Some(shift);
            file.srvs = roots;
            (file.tsrv_shift_dword, file.tsrvs) = super::tsrvs_of(tsrvs).unwrap();
            file.tuavs = super::tuavs_of(tuavs).unwrap();
            assert!(file.binds_directly());
            assert!(file.validate_shipped(sidecars).is_ok(), "{stem}");
            assert!(file.validate_shifts().is_ok(), "{stem}");
            file.tsrvs[0].2 += 1;
            assert!(file.validate_shipped(sidecars).is_err());
        }
    }

    #[test]
    fn a_shipped_replacement_declares_only_what_its_code_binds() {
        let mut file = test_file("x.compute.direct.dxil");
        file.cbvs.push((128, 0, 0));
        let no_sidecars = ["", "", "", ""];
        // (not the shipped sidecars: the comparison refuses first)
        assert!(file.validate_sidecars(Some(&no_sidecars)).is_err());
        assert!(file.validate_sidecars(None).is_ok());
        file.bindings.push(Binding { kind: 4, space: ROOT_CBV_SPACE, lower: 248, upper: 248, resource_kind: Some(super::KIND_STRUCTURE) });
        file.views.push(View { k: 0, slot: 1, dword: 8, positions: false });
        assert!(file.validate_sidecars(None).is_ok());
    }

    /// The direct versions as built (`target/shader-replace`, or the folder
    /// `BEER_SHADER_REPLACE` names), with direct bindings on: all read and
    /// none refused; with them off, none read.
    #[test]
    #[ignore = "needs the built replacement shaders"]
    fn built_direct_replacements_are_usable() {
        let dir = std::env::var_os("BEER_SHADER_REPLACE")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shader-replace"));
        let files = beer_shader::emit::with_direct_bindings(true, || super::read(&dir)).unwrap();
        for &(stem, _) in super::DIRECT_SHIPPED {
            let (hash, stage, _) = key(&format!("{stem}.dxil"), ".dxil").unwrap();
            let file = files.get(&(hash, stage)).unwrap_or_else(|| panic!("{stem} refused"));
            assert!(file.binds_directly(), "{stem}");
            let path = file.path.to_string_lossy();
            assert!(path.ends_with(".direct.dxil") || path.ends_with(".direct.steady.dxil"), "{stem}");
        }
        let files = beer_shader::emit::with_direct_bindings(false, || super::read(&dir)).unwrap();
        assert!(files.values().all(|f| !f.binds_directly()));
    }

    #[test]
    fn a_table_view_binds_only_where_declared() {
        use beer_shader::emit::{HostShader, PROMOTED_TABLE_SRV_SPACE, Promoted};
        let host = HostShader {
            stage: beer_shader::HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: vec![5],
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted: Promoted {
                table_srvs: vec![(0, 0, 3, 2)],
                table_uavs: vec![(0, 1, 16, 2), (2, 1, 18, 2)],
                ..Promoted::default()
            },
        };
        let binding = |kind, space| Binding { kind, space, lower: 0, upper: 0, resource_kind: Some(2) };
        let typed_uav = binding(6, PROMOTED_TABLE_SRV_SPACE);
        assert!(super::declared(&host, &typed_uav, 0));
        assert!(super::declared(&host, &typed_uav, 2));
        assert!(!super::declared(&host, &typed_uav, 1));
        assert!(!super::declared(&host, &binding(6, ROOT_CBV_SPACE), 0));
        assert!(!super::declared(&host, &binding(7, PROMOTED_TABLE_SRV_SPACE), 0));
        assert!(super::declared(&host, &binding(3, PROMOTED_TABLE_SRV_SPACE), 0));
        assert!(!super::declared(&host, &binding(3, PROMOTED_TABLE_SRV_SPACE), 2));
        for kind in [3, 6] {
            let wrong = Binding { resource_kind: Some(10), ..binding(kind, PROMOTED_TABLE_SRV_SPACE) };
            assert!(!super::declared(&host, &wrong, 0));
        }
        // Without direct bindings no table view binds, as before.
        let plain = HostShader { promoted: Promoted::default(), ..host };
        assert!(!super::declared(&plain, &typed_uav, 0));
        assert!(!super::declared(&plain, &binding(3, PROMOTED_TABLE_SRV_SPACE), 0));
    }

    #[test]
    fn a_replacement_that_binds_directly_takes_its_sidecars_in() {
        use beer_shader::emit::{HostShader, PROMOTED_CBV_BASE, Promoted, SLOT_SHIFTS, SLOT_TABLES, USER_PROMOTED_SRV_SHIFTS};
        use beer_shader::RootType;
        let base = HostShader {
            stage: beer_shader::HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: vec![3],
            root_srvs: vec![SLOT_TABLES, SLOT_SHIFTS],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted: Promoted::default(),
        };
        // A replacement without sidecars of a translation without direct bindings: unchanged.
        let mut with = base.clone();
        let mut plain = test_file("x.compute.dxil");
        assert!(super::with_direct(&mut with, &plain).is_ok());
        assert_eq!(with, base);
        // One with: its views put in, the shifts' dword read.
        plain.bindings.push(Binding { kind: 4, space: ROOT_CBV_SPACE, lower: SLOT_TABLES.into(), upper: SLOT_TABLES.into(), resource_kind: Some(11) });
        plain.cbvs.push((PROMOTED_CBV_BASE, 0, 177));
        plain.srvs.push((128, 1, 0, 96));
        plain.srv_shift_dword = Some(7);
        plain.tuavs.push((0, 1, 1, 2));
        let mut with = base.clone();
        assert!(super::with_direct(&mut with, &plain).is_ok());
        assert_eq!(with.root_cbvs, [3, PROMOTED_CBV_BASE]);
        assert_eq!(with.root_srvs, [SLOT_TABLES, 128]);
        assert_eq!(with.promoted.cbvs, [(PROMOTED_CBV_BASE, 0, 177)]);
        assert_eq!(with.promoted.table_uavs, [(0, 1, 1, 2)]);
        assert!(with.user_data.iter().any(|u| u.index == 7 && u.root == RootType::Other(USER_PROMOTED_SRV_SHIFTS)));
        // Its shift dword one the program reads: refused.
        let mut with = base.clone();
        with.user_data.push(beer_shader::emit::UserData { index: 7, slot: 0, root: RootType::Constants, dword: 0 });
        assert!(super::with_direct(&mut with, &plain).is_err());
    }

    #[test]
    fn new_replacements_are_on_and_mesh_extras_off_by_default() {
        assert_eq!(held_for("1cd9bc634417a981.pixel.dxil", None, None), None);
        assert_eq!(held_for("1cd9bc634417a981.pixel.dxil", Some("0"), None), Some("BEER_REPLACE_NEW=0"));
        assert!(held_for("89a622617919c92a.mesh.dxil", None, None).is_some());
        assert_eq!(held_for("89a622617919c92a.mesh.dxil", None, Some("1")), None);
        // Neither the old replacements nor a longer name that starts alike.
        assert_eq!(held_for("eae3498e6553afa8.compute.dxil", Some("0"), None), None);
        assert_eq!(held_for("89a622617919c92a.meshy.dxil", None, None), None);
        assert!(!retired("89a622617919c92a.mesh.dxil"));
    }

    #[test]
    fn the_large_cascades_replacement_is_left_out_only_on_rtx_50_with_616_to_620() {
        let large = 173_416;
        assert!(cascades_compiler_risk(large, Some(61664), true, false));
        assert!(cascades_compiler_risk(large, Some(62099), true, false));
        assert!(!cascades_compiler_risk(large, Some(62100), true, false));
        assert!(!cascades_compiler_risk(large, Some(61599), true, false));
        assert!(!cascades_compiler_risk(large, Some(61664), false, false));
        assert!(!cascades_compiler_risk(large, None, true, false));
        assert!(!cascades_compiler_risk(41_000, Some(61664), true, false));
        assert!(!cascades_compiler_risk(large, Some(61664), true, true));
    }

    #[test]
    fn retired_replacements_match_whole_names_only() {
        assert!(retired("a6a6702e5c2a8ba9.mesh.dxil"));
        assert!(retired("b7a81f5b96f4ca93.mesh.views"));
        assert!(retired("6697dff15287e544.compute.dxil"));
        assert!(!retired("6697dff15287e544.pixel.dxil"));
        assert!(!retired("a6a6702e5c2a8ba9.meshx.dxil"));
        assert!(!retired("a6a6702e5c2a8ba9.pixel.dxil"));
        assert!(!retired("0000caed66eea3b1.compute.dxil"));
    }

    #[test]
    fn replacement_hash_preserves_the_filename_format() {
        let (hash, stage, _) = key("0000caed66eea3b1.compute.dxil", ".dxil").unwrap();
        assert_eq!(hash, ReplacementHash(0x0000_caed_66ee_a3b1));
        assert_eq!(hash.to_string(), "0000caed66eea3b1");
        assert_eq!(stage, "compute");
        for invalid in ["0000CAED66EEA3B1", "0000caed66eea3", "0000caed66eea3bZ"] {
            assert!(ReplacementHash::parse(invalid).is_none());
        }
    }
}

#[cfg(test)]
mod hdr_tests {
    use super::*;

    /// A pixel container with a DXIL part and a PSV0 part, binding the
    /// layer's constants (`b13 space50`) or nothing.
    fn minimal_pixel_dxil(with_layer_constants: bool) -> Vec<u8> {
        let mut dxil = Vec::new();
        dxil.extend_from_slice(&0x0000_0066u32.to_le_bytes()); // pixel, shader model 6.6
        dxil.extend_from_slice(&7u32.to_le_bytes()); // 7 dwords
        dxil.extend_from_slice(b"DXIL");
        dxil.extend_from_slice(&0x0001_0006u32.to_le_bytes());
        dxil.extend_from_slice(&16u32.to_le_bytes()); // the bitcode 16 bytes on
        dxil.extend_from_slice(&4u32.to_le_bytes()); // its length
        dxil.extend_from_slice(&[b'B', b'C', 0xC0, 0xDE]);
        let mut psv0 = Vec::new();
        psv0.extend_from_slice(&24u32.to_le_bytes()); // the info's size
        psv0.extend_from_slice(&[0u8; 24]);
        if with_layer_constants {
            psv0.extend_from_slice(&1u32.to_le_bytes()); // one resource
            psv0.extend_from_slice(&24u32.to_le_bytes()); // of 24 bytes
            for w in [2u32, crate::tonemap::LAYER_CONSTANTS_SPACE, 13, 13, 0, 0] {
                psv0.extend_from_slice(&w.to_le_bytes());
            }
        } else {
            psv0.extend_from_slice(&0u32.to_le_bytes());
        }
        let parts: [([u8; 4], &[u8]); 2] = [(*b"DXIL", &dxil), (*b"PSV0", &psv0)];
        let table = 32 + 4 * parts.len();
        let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"DXBC");
        out.extend([0u8; 16]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        let mut at = table;
        for (_, d) in &parts {
            out.extend_from_slice(&(at as u32).to_le_bytes());
            at += 8 + d.len();
        }
        for (tag, d) in &parts {
            out.extend_from_slice(tag);
            out.extend_from_slice(&(d.len() as u32).to_le_bytes());
            out.extend_from_slice(d);
        }
        let digest = beer_shader::emit::container_digest(&out);
        out[4..20].copy_from_slice(&digest);
        out
    }

    #[test]
    fn the_folder_passes_over_hdr_files_which_are_read_on_their_own() {
        let program = (ReplacementHash::parse("7c649c422f6208e4").unwrap(), "pixel");
        assert_eq!(key("7c649c422f6208e4.pixel.hdr.dxil", HDR_SUFFIX).map(|(h, s, _)| (h, s)), Some(program));
        // Not a stage named `pixel.hdr` for the plain reading.
        assert_eq!(key("7c649c422f6208e4.pixel.hdr.dxil", ".dxil"), None);

        let tmp = std::env::temp_dir().join(format!("beer_hdr_replace_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("7c649c422f6208e4.pixel.dxil"), minimal_pixel_dxil(false)).unwrap();
        std::fs::write(tmp.join("7c649c422f6208e4.pixel.hdr.dxil"), minimal_pixel_dxil(true)).unwrap();
        // Only an HDR file: nothing of it for the plain reading.
        std::fs::write(tmp.join("6c948c6e56430fb7.pixel.hdr.dxil"), minimal_pixel_dxil(true)).unwrap();

        let plain = read(&tmp).unwrap();
        assert_eq!(plain.len(), 1);
        let file = &plain[&program];
        assert!(file.path.to_string_lossy().ends_with("7c649c422f6208e4.pixel.dxil"));
        assert!(!file.bindings.iter().any(layer_constants_binding));

        let hdr = read_hdr(&tmp);
        assert_eq!(hdr.len(), 2);
        let file = &hdr[&program];
        assert!(file.path.to_string_lossy().ends_with("7c649c422f6208e4.pixel.hdr.dxil"));
        assert!(file.bindings.iter().any(layer_constants_binding));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_layer_constants_bind_at_b13_of_space_50_only() {
        let at = |space, lower| Binding { kind: 2, space, lower, upper: lower, resource_kind: None };
        assert!(layer_constants_binding(&at(crate::tonemap::LAYER_CONSTANTS_SPACE, 13)));
        assert!(!layer_constants_binding(&at(USER_DATA_SPACE, 0)));
        assert!(!layer_constants_binding(&Binding { kind: 3, ..at(crate::tonemap::LAYER_CONSTANTS_SPACE, 13) }));
        // None in use: no pipeline gets them.
        assert!(!layer_constants("0000000000000001"));
    }
}
