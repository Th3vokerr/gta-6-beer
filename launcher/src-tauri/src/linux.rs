//! The launcher on Linux. beer.exe stays the Windows program: it runs through
//! Proton (with umu-launcher) or the player's own Wine, by `linux/run.sh`,
//! which gives it the launcher's Linux paths as Windows paths and finds the
//! runner. The launcher builds beer.exe's command as on Windows ([`wrap`]
//! puts the script in front), and Fix checks the runner, the prefix and the
//! Microsoft shader compiler, each with a one-click fix ([`checks`]).
//!
//! Compiled on Linux, and in tests everywhere, so the parts that do not need
//! Linux are tested on Windows too.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::{
    ffi::OsStr,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::{
    config::{Config, LinuxRunner},
    pcsetup::{Check, Status},
};

/// The x64 `d3dcompiler_47.dll` of the Microsoft Windows SDK that
/// `linux/setup.sh --install-compiler` installs (`linux/common.sh`).
pub const COMPILER_SHA256: &str = "3e56c1a0867aa04cbca948b3664fcac5d51275865cd044a45a3fd6ce636ee914";

const UMU_RELEASES: &str = "https://github.com/Open-Wine-Components/umu-launcher/releases";
const PROTON_RELEASES: &str = "https://github.com/GloriousEggroll/proton-ge-custom/releases";
const VKD3D_RELEASES: &str = "https://github.com/HansKristian-Work/vkd3d-proton/releases";

fn uses_wine(runner: &LinuxRunner) -> bool {
    runner.runner == "wine"
}

/// The script `name` in the `linux` folder beside beer.exe (the Linux
/// archive), or above it (a source checkout's cargo output).
pub fn script(exe: &Path, name: &str) -> Option<PathBuf> {
    exe.ancestors().skip(1).take(6).map(|dir| dir.join("linux").join(name)).find(|path| path.is_file())
}

/// What `linux/run.sh` reads of the runner: which one, and the Proton folder,
/// the Wine program and the prefix when they are set.
fn runner_env(runner: &LinuxRunner) -> Vec<(&'static str, &OsStr)> {
    let wine = uses_wine(runner);
    let mut env = vec![("BEER_RUNNER", OsStr::new(if wine { "wine" } else { "proton" }))];
    let (key, tool) = if wine { ("WINE", &runner.wine) } else { ("PROTONPATH", &runner.proton) };
    if !tool.as_os_str().is_empty() {
        env.push((key, tool.as_os_str()));
    }
    if !runner.prefix.as_os_str().is_empty() {
        env.push(("WINEPREFIX", runner.prefix.as_os_str()));
    }
    env
}

/// `command`, beer.exe with its arguments, environment and folder as the
/// launcher makes them on Windows, run through `linux/run.sh --launcher`.
/// Its output is piped, as the launcher reads it.
pub fn wrap(command: &Command, runner: &LinuxRunner) -> Result<Command> {
    let exe = Path::new(command.get_program());
    let script = script(exe, "run.sh")
        .context("linux/run.sh is missing beside beer.exe. Extract the complete Linux archive into one folder.")?;
    let mut wrapped = Command::new("bash");
    wrapped.arg(script).arg("--launcher").arg("--").args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        wrapped.current_dir(dir);
    }
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => wrapped.env(key, value),
            None => wrapped.env_remove(key),
        };
    }
    wrapped.env("BEER_CORE", exe);
    for (key, value) in runner_env(runner) {
        wrapped.env(key, value);
    }
    wrapped.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // A process group of its own: Stop ends the runner and all it started.
        wrapped.process_group(0);
    }
    Ok(wrapped)
}

/// Asks the runner's process group (led by `leader`, [`wrap`]) to end:
/// Proton, Wine and beer.exe. The launcher then kills the leader itself.
#[cfg(target_os = "linux")]
pub fn stop_group(leader: u32) {
    let _ = Command::new("kill")
        .args(["-TERM", "--"])
        .arg(format!("-{leader}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Opens a folder or a link with the desktop's own program.
pub fn open(target: &OsStr) -> Result<()> {
    Command::new("xdg-open")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("xdg-open is missing: install xdg-utils")?;
    Ok(())
}

/// The program `name` on the PATH.
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|file| executable(file))
}

fn executable(file: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        file.is_file()
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute())
}

/// The prefix `linux/run.sh` uses for `runner`: the chosen one, the
/// `WINEPREFIX` the launcher was started with, or one per runner in
/// `$XDG_DATA_HOME/beer`.
fn prefix(runner: &LinuxRunner) -> Option<PathBuf> {
    if !runner.prefix.as_os_str().is_empty() {
        return Some(runner.prefix.clone());
    }
    if let Some(prefix) = std::env::var_os("WINEPREFIX").filter(|p| !p.is_empty()) {
        return Some(prefix.into());
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(home()?.join(".local").join("share")))?;
    Some(data.join("beer").join(if uses_wine(runner) { "wine" } else { "proton" }))
}

/// The GE-Proton version in a folder's name (`GE-Proton11-16`).
fn ge_version(name: &str) -> Option<(u32, u32)> {
    let rest = name.strip_prefix("GE-Proton")?;
    let (major, rest) = rest.split_once('-')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let after = &rest[digits..];
    if digits == 0 || !(after.is_empty() || after.starts_with(['-', '.'])) {
        return None;
    }
    Some((major.parse().ok()?, rest[..digits].parse().ok()?))
}

/// The Proton `linux/run.sh` takes when none is chosen: GE-Proton 11-16 or
/// newer (the newest), then Proton Experimental, then an older GE-Proton.
fn pick_proton(ge: &[PathBuf], experimental: Option<&Path>) -> Option<PathBuf> {
    let best = ge
        .iter()
        .filter_map(|dir| Some((ge_version(dir.file_name()?.to_str()?)?, dir)))
        .max_by_key(|(version, _)| *version);
    match best {
        Some((version, dir)) if version >= (11, 16) => Some(dir.clone()),
        _ => experimental
            .map(Path::to_owned)
            .or_else(|| best.map(|(_, dir)| dir.clone()))
            .or_else(|| ge.first().cloned()),
    }
}

fn is_proton(dir: &Path) -> bool {
    executable(&dir.join("proton"))
}

/// The Proton folder a start would use, if one is found.
fn find_proton(runner: &LinuxRunner) -> Option<PathBuf> {
    let chosen = Some(runner.proton.clone())
        .filter(|dir| !dir.as_os_str().is_empty())
        .or_else(|| std::env::var_os("PROTONPATH").filter(|p| !p.is_empty()).map(PathBuf::from));
    if let Some(dir) = chosen {
        return is_proton(&dir).then_some(dir);
    }
    let home = home()?;
    let steams = [
        home.join(".local/share/Steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        PathBuf::from("/usr/share/steam"),
    ];
    let mut ge = Vec::new();
    let mut experimental = None;
    for steam in &steams {
        if let Ok(entries) = fs::read_dir(steam.join("compatibilitytools.d")) {
            ge.extend(
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|dir| dir.file_name().and_then(OsStr::to_str).is_some_and(|n| n.starts_with("GE-Proton")))
                    .filter(|dir| is_proton(dir)),
            );
        }
        let candidate = steam.join("steamapps/common/Proton - Experimental");
        if experimental.is_none() && is_proton(&candidate) {
            experimental = Some(candidate);
        }
    }
    ge.sort();
    pick_proton(&ge, experimental.as_deref())
}

fn sha256(file: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(file).and_then(|mut f| f.read_to_end(&mut bytes)).ok()?;
    Some(format!("{:x}", Sha256::digest(&bytes)))
}

/// Whether the verified compiler is beside beer.exe or in the prefix.
fn compiler_found(root: &Path, prefix: Option<&Path>) -> bool {
    let mut places = vec![root.join("d3dcompiler_47.dll")];
    if let Some(prefix) = prefix {
        for system in [prefix.join("drive_c"), prefix.join("pfx").join("drive_c")] {
            places.push(system.join("windows").join("system32").join("d3dcompiler_47.dll"));
        }
    }
    places.iter().any(|file| sha256(file).as_deref() == Some(COMPILER_SHA256))
}

/// A native x64 DLL `name` (not Wine's own) beside beer.exe or in the prefix.
fn native_dll(root: &Path, prefix: Option<&Path>, name: &str) -> bool {
    let mut places = vec![root.join(name)];
    if let Some(prefix) = prefix {
        places.push(prefix.join("drive_c").join("windows").join("system32").join(name));
    }
    places.iter().any(|file| {
        let mut head = vec![0u8; 512];
        let read = fs::File::open(file).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
        // Wine's own DLLs say so in their DOS stub.
        read >= 64 && head.starts_with(b"MZ") && !head[..read].windows(16).any(|w| w == b"Wine builtin DLL")
    })
}

fn wine_program(runner: &LinuxRunner) -> Option<PathBuf> {
    if runner.wine.as_os_str().is_empty() {
        which("wine")
    } else {
        Some(runner.wine.clone()).filter(|file| executable(file))
    }
}

/// Fix's checks on Linux: the runner's, then `shared` (Beer's own files).
pub fn checks(config: &Config, root: &Path, shared: Vec<Check>) -> Vec<Check> {
    let runner = &config.linux;
    let prefix = prefix(runner);
    let mut checks = Vec::new();
    if uses_wine(runner) {
        let wine = wine_program(runner);
        checks.push(match &wine {
            Some(path) => Check::new("wine", "Wine", Status::Ok, path.display().to_string()),
            None => Check::new(
                "wine",
                "Wine",
                Status::Bad,
                "Wine was not found. Install it, or choose its program in More -> Advanced -> Linux runner.",
            ),
        });
        let ready = prefix.as_deref().is_some_and(|p| p.join("drive_c").is_dir());
        let shown = prefix.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
        checks.push(if ready {
            Check::new("linuxprefix", "Wine prefix", Status::Ok, shown)
        } else {
            Check::new("linuxprefix", "Wine prefix", Status::Bad, format!("No prefix yet at {shown}."))
                .fix("Create prefix", false, false)
        });
        let d3d = ["d3d12.dll", "d3d12core.dll", "dxgi.dll"]
            .into_iter()
            .filter(|dll| !native_dll(root, prefix.as_deref(), dll))
            .collect::<Vec<_>>();
        checks.push(if d3d.is_empty() {
            Check::new("vkd3d", "vkd3d-proton and DXVK", Status::Ok, "Native D3D12 and DXGI found.")
        } else {
            Check::new(
                "vkd3d",
                "vkd3d-proton and DXVK",
                Status::Bad,
                format!("Missing native {} in the prefix or beside beer.exe.", d3d.join(", ")),
            )
            .fix("Get vkd3d-proton", false, false)
        });
    } else {
        checks.push(match which("umu-run") {
            Some(path) => Check::new("umu", "umu-launcher", Status::Ok, path.display().to_string()),
            None => Check::new("umu", "umu-launcher", Status::Bad, "umu-run was not found. Beer runs Proton through it.")
                .fix("Get umu-launcher", false, false),
        });
        checks.push(match find_proton(runner) {
            Some(dir) => Check::new("proton", "Proton", Status::Ok, dir.display().to_string()),
            None => Check::new(
                "proton",
                "Proton",
                Status::Bad,
                "No Proton found. Install GE-Proton 11-16 or later, or Proton Experimental from Steam.",
            )
            .fix("Get GE-Proton", false, false),
        });
    }
    checks.push(if compiler_found(root, prefix.as_deref()) {
        Check::new("compiler", "Shader compiler", Status::Ok, "Microsoft d3dcompiler_47.dll, verified.")
    } else {
        Check::new(
            "compiler",
            "Shader compiler",
            Status::Bad,
            "Beer needs Microsoft's d3dcompiler_47.dll. It is downloaded from Microsoft (Windows SDK) and checked against its SHA-256.",
        )
        .fix("Install shader compiler", false, false)
    });
    checks.extend(shared);
    checks
}

fn opened(url: &str) -> Result<String> {
    open(OsStr::new(url))?;
    Ok("Opened the download page in your browser.".into())
}

/// Applies the Linux fix `id`, or `None` when `id` is not one of these.
pub fn apply(id: &str, config: &Config) -> Option<Result<String>> {
    let runner = &config.linux;
    Some(match id {
        "umu" => opened(UMU_RELEASES),
        "proton" => opened(PROTON_RELEASES),
        "vkd3d" => opened(VKD3D_RELEASES),
        "linuxprefix" => create_prefix(runner),
        "compiler" => install_compiler(config),
        _ => return None,
    })
}

fn create_prefix(runner: &LinuxRunner) -> Result<String> {
    let wine = wine_program(runner).context("Install Wine first, or choose its program.")?;
    let prefix = prefix(runner).context("Set HOME, or choose a prefix folder.")?;
    fs::create_dir_all(&prefix).with_context(|| format!("Creating {}", prefix.display()))?;
    let out = Command::new(&wine)
        .arg("wineboot")
        .arg("--init")
        .env("WINEPREFIX", &prefix)
        .env("WINEARCH", "win64")
        .stdin(Stdio::null())
        .output()
        .context("Starting wineboot")?;
    ensure!(out.status.success(), "wineboot failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(format!("Wine prefix created at {}.", prefix.display()))
}

fn install_compiler(config: &Config) -> Result<String> {
    let exe = &config.paths.beer_exe;
    let script = script(exe, "setup.sh").context("linux/setup.sh is missing beside beer.exe.")?;
    let mut command = Command::new("bash");
    command.arg(script).arg("--install-compiler").env("BEER_CORE", exe).stdin(Stdio::null());
    for (key, value) in runner_env(&config.linux) {
        command.env(key, value);
    }
    let out = command.output().context("Running linux/setup.sh")?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    ensure!(out.status.success(), "The shader compiler was not installed: {}", text(&out.stderr));
    Ok(text(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn ge_proton_names_are_read_by_major_and_minor() {
        assert_eq!(ge_version("GE-Proton11-16"), Some((11, 16)));
        assert_eq!(ge_version("GE-Proton10-4-rtsp"), Some((10, 4)));
        assert_eq!(ge_version("GE-Proton9-27.1"), Some((9, 27)));
        assert_eq!(ge_version("GE-Proton11-x"), None);
        assert_eq!(ge_version("GE-Proton11-16x"), None);
        assert_eq!(ge_version("Proton-11"), None);
    }

    #[test]
    fn the_newest_recent_ge_proton_comes_before_experimental() {
        let ge = |names: &[&str]| names.iter().map(|n| PathBuf::from("/steam/compatibilitytools.d").join(n)).collect::<Vec<_>>();
        let experimental = Path::new("/steam/steamapps/common/Proton - Experimental");
        let recent = ge(&["GE-Proton11-16", "GE-Proton11-17", "GE-Proton9-27"]);
        assert!(pick_proton(&recent, Some(experimental)).unwrap().ends_with("GE-Proton11-17"));
        let old = ge(&["GE-Proton10-4", "GE-Proton11-3"]);
        assert_eq!(pick_proton(&old, Some(experimental)).as_deref(), Some(experimental));
        assert!(pick_proton(&old, None).unwrap().ends_with("GE-Proton11-3"));
        assert!(pick_proton(&ge(&["GE-Proton-custom"]), None).unwrap().ends_with("GE-Proton-custom"));
        assert_eq!(pick_proton(&[], None), None);
    }

    #[test]
    fn the_wrapped_command_keeps_beers_arguments_environment_and_folder() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("linux")).unwrap();
        fs::write(temp.path().join("linux").join("run.sh"), "").unwrap();
        let exe = temp.path().join("beer.exe");
        let mut beer = Command::new(&exe);
        beer.current_dir(temp.path())
            .env("BEER_GAME_DIR", "/games/title")
            .env_remove("BEER_OLD")
            .args(["run", "/games/title/game.exe", "--execute"]);
        let runner = LinuxRunner { runner: "wine".into(), wine: "/opt/wine/bin/wine".into(), ..Default::default() };
        let wrapped = wrap(&beer, &runner).unwrap();
        assert_eq!(wrapped.get_program(), "bash");
        let args: Vec<OsString> = wrapped.get_args().map(OsStr::to_owned).collect();
        assert_eq!(args[0], temp.path().join("linux").join("run.sh").into_os_string());
        assert_eq!(&args[1..], ["--launcher", "--", "run", "/games/title/game.exe", "--execute"].map(OsString::from));
        assert_eq!(wrapped.get_current_dir(), Some(temp.path()));
        let env: Vec<_> = wrapped.get_envs().map(|(k, v)| (k.to_owned(), v.map(OsStr::to_owned))).collect();
        for (key, value) in [
            ("BEER_GAME_DIR", Some("/games/title")),
            ("BEER_OLD", None),
            ("BEER_RUNNER", Some("wine")),
            ("WINE", Some("/opt/wine/bin/wine")),
        ] {
            assert!(env.contains(&(key.into(), value.map(OsString::from))), "{key}");
        }
        assert!(env.contains(&("BEER_CORE".into(), Some(exe.into_os_string()))));
        assert!(!env.iter().any(|(k, _)| k == "PROTONPATH" || k == "WINEPREFIX"));
        // Proton is the default runner; no script, no start.
        assert!(runner_env(&LinuxRunner::default()).contains(&("BEER_RUNNER", OsStr::new("proton"))));
        assert!(wrap(&Command::new("/elsewhere/beer.exe"), &runner).is_err());
    }

    #[test]
    fn wine_builtin_dlls_do_not_count_as_native() {
        let temp = tempfile::tempdir().unwrap();
        let mut native = b"MZ".to_vec();
        native.resize(128, 0);
        fs::write(temp.path().join("d3d12.dll"), &native).unwrap();
        let mut builtin = native.clone();
        builtin[64..80].copy_from_slice(b"Wine builtin DLL");
        fs::write(temp.path().join("dxgi.dll"), builtin).unwrap();
        assert!(native_dll(temp.path(), None, "d3d12.dll"));
        assert!(!native_dll(temp.path(), None, "dxgi.dll"));
        assert!(!native_dll(temp.path(), None, "d3d12core.dll"));
    }
}
