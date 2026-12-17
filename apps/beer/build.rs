//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`); and a `.views`, `.interface` or direct-binding
//! sidecar (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`) file beside a source is
//! copied beside the output. A `<16 hex>.<stage>.direct.hlsl` is compiled
//! the same way (the version of a replacement with direct bindings). A file that fails, or is misnamed,
//! fails the build.
//!
//! `<16 hex>.<stage>.steady.hlsl` (and `.direct.steady.hlsl`) is the same
//! program's source under a define, included by name: the version read in
//! its place with `BEER_GI_STEADY` on (`crates/beer-gpu/src/shader_replace.rs`).
//! It is made again when the source it includes changes.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads.
//!
//! `<16 hex>.<stage>.hdr.hlsl` is the HDR tone mapper's replacement of the
//! same program (`crates/beer-gpu/src/tonemap.rs`), compiled to
//! `<16 hex>.<stage>.hdr.dxil`. A source that includes `renodx/...` is given
//! the RenoDX shader library's folder (`third-party/renodx`) to include from,
//! and is made again when a file of that library changes.
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
    }
    replacements();
    build_id();
    icon();
}

/// Links the launcher's mug icon (`launcher/src-tauri/icons/icon.ico`) as icon
/// group 1: Explorer shows it for `beer.exe`, and the game window loads it for
/// its title bar and taskbar button. The `.res` is written here from the
/// `.ico` (no resource compiler needed) and handed to the MSVC linker.
fn icon() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest.join("../../launcher/src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    let ico = std::fs::read(&ico_path).expect("launcher/src-tauri/icons/icon.ico");
    let res = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("beer-icon.res");
    std::fs::write(&res, icon_res(&ico)).unwrap();
    println!("cargo:rustc-link-arg-bins={}", res.display());
}

/// A `.res` file holding each image of an `.ico` as an RT_ICON (ids 1..) and
/// the RT_GROUP_ICON 1 that lists them.
fn icon_res(ico: &[u8]) -> Vec<u8> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const EN_US: u16 = 0x0409;
    let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap());
    assert!(ico.len() >= 6 && u16_at(0) == 0 && u16_at(2) == 1, "icon.ico is not an icon file");
    let count = u16_at(4) as usize;

    fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, language: u16, data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&32u32.to_le_bytes());
        out.extend_from_slice(&[0xFF, 0xFF]);
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&[0xFF, 0xFF]);
        out.extend_from_slice(&name.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // data version
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&language.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // version
        out.extend_from_slice(&0u32.to_le_bytes()); // characteristics
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    // The empty entry every .res file starts with.
    let mut out = Vec::new();
    entry(&mut out, 0, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&ico[0..6]);
    for i in 0..count {
        let at = 6 + i * 16;
        let (size, offset) = (u32_at(at + 8) as usize, u32_at(at + 12) as usize);
        let id = (i + 1) as u16;
        entry(&mut out, RT_ICON, id, 0x1010, EN_US, &ico[offset..offset + size]);
        group.extend_from_slice(&ico[at..at + 12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut out, RT_GROUP_ICON, 1, 0x1030, EN_US, &group);
    out
}

/// Embeds `BEER_BUILD_ID` (set by `scripts/build-release.ps1` to the commit
/// and a per-build nonce; `dev` otherwise) as `BUILD_ID` in `main.rs`. The
/// release script looks for that exact text in the executable it packages,
/// so it cannot ship an executable left over from an earlier build.
fn build_id() {
    println!("cargo:rerun-if-env-changed=BEER_BUILD_ID");
    let id = std::env::var("BEER_BUILD_ID").ok().filter(|v| !v.is_empty());
    println!("cargo:rustc-env=BEER_BUILD_ID={}", id.as_deref().unwrap_or("dev"));
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` or
/// `<16 hex>.<stage>.direct`, or either with `.steady` after it (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let name = name.strip_suffix(".steady").unwrap_or(name);
    let name = name.strip_suffix(".direct").unwrap_or(name);
    let name = name.strip_suffix(".hdr").unwrap_or(name);
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(dir: &Path, newest: &mut Option<SystemTime>) {
    newest_of(dir, &["hlsli", "h"], newest);
}

/// The newest file under `dir` with one of the extensions `kinds`.
fn newest_of(dir: &Path, kinds: &[&str], newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            newest_of(&path, kinds, newest);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| kinds.contains(&e)) {
            *newest = (*newest).max(modified(&path));
        }
    }
}

/// Whether a source includes the RenoDX shader library (`renodx/...`).
fn uses_renodx(from: &Path) -> bool {
    std::fs::read_to_string(from).is_ok_and(|text| text.contains("#include \"renodx/"))
}

fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(dxc: &Path, from: &Path, to: &Path, profile: &str, include: Option<&Path>) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    command
        .args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"])
        .args(extra_flags(from)?);
    if let Some(dir) = include {
        command.arg("-I").arg(dir);
    }
    let run = command
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// The flags a replacement asks for on a line `// beer-build: <flags>` among
/// its first lines; only those in `ALLOWED` are taken.
fn extra_flags(from: &Path) -> Result<Vec<&'static str>, String> {
    const ALLOWED: &[&str] = &["-enable-16bit-types"];
    let text = std::fs::read_to_string(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut flags = Vec::new();
    for line in text.lines().take(8) {
        let Some(asked) = line.trim().strip_prefix("// beer-build:") else { continue };
        for flag in asked.split_whitespace() {
            let known = ALLOWED.iter().find(|&&a| a == flag);
            flags.push(*known.ok_or_else(|| format!("{}: flag {flag} is not one of {ALLOWED:?}", from.display()))?);
        }
    }
    Ok(flags)
}

// The output directory is locked across builds. Within a build every job
// owns a distinct destination (and staging file). Limit parallel DXC memory
// use even on large machines, and keep cargo -j1 serial.
fn compile_pending(jobs: Vec<(&Path, PathBuf, &str, Option<&Path>)>, failed: &mut Vec<String>) {
    if jobs.is_empty() {
        return;
    }
    let compiler = dxc();
    let workers = std::env::var("NUM_JOBS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 4)
        .min(jobs.len());
    let queue = std::sync::Mutex::new(jobs.into_iter());
    let worker = || {
        std::iter::from_fn(|| queue.lock().unwrap().next())
            .filter_map(|(from, to, profile, include)| compile(&compiler, from, &to, profile, include).err())
            .collect::<Vec<_>>()
    };
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..workers).map(|_| scope.spawn(worker)).collect();
        failed.extend(worker());
        for handle in others {
            failed.extend(handle.join().unwrap());
        }
    });
    failed.sort_unstable();
}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    let third_party = repo.join("third-party");
    let renodx = third_party.join("renodx");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", renodx.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    let Ok(entries) = std::fs::read_dir(&sources) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    // Debug, release and cross-target builds share this output, even with
    // separate Cargo target directories. Serialize the freshness check and
    // publication so another build cannot rename the same DXC staging file.
    let guard = std::fs::File::options().create(true).truncate(false).read(true).write(true)
        .open(repo.join("target").join("shader-replace.lock"))
        .expect("open shader replacement build lock");
    guard.lock().expect("lock shader replacement outputs");
    let mut include = None;
    newest_include(&shaders, &mut include);
    let mut library = include;
    newest_of(&renodx, &["hlsl", "hlsli"], &mut library);
    let mut jobs = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface" | "cbvs" | "srvs" | "tsrvs" | "tuavs") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        let to = out.join(format!("{name}.dxil"));
        // A `.steady` source is the program's own under a define: as new as the newer of the two.
        let from = match name.strip_suffix(".steady") {
            Some(base) => from.max(modified(&sources.join(format!("{base}.hlsl")))),
            None => from,
        };
        let renodx_used = uses_renodx(path);
        let include = if renodx_used { library } else { include };
        if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
            continue;
        }
        jobs.push((path.as_path(), to, profile, renodx_used.then_some(third_party.as_path())));
    }
    compile_pending(jobs, &mut failed);
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
}
