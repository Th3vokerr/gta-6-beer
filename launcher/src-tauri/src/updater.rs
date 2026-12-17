use std::{
    cmp::Ordering,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tempfile::NamedTempFile;
use zip::ZipArchive;

use crate::process;

mod install;
pub mod versions;

pub const REPO: &str = "readmet3xt-lab/Beer";

/// Where releases are published: the project's GitHub releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    GitHub,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::GitHub => "GitHub",
        }
    }

    fn latest_api(self) -> String {
        match self {
            Source::GitHub => format!("https://api.github.com/repos/{REPO}/releases/latest"),
        }
    }

    fn latest_page(self) -> String {
        match self {
            Source::GitHub => format!("https://github.com/{REPO}/releases/latest"),
        }
    }
}
pub const ASSET_NAME: &str = "beer-win64.zip";
const CORE: &str = "beer.exe";
const LAUNCHER: &str = "beer-launcher.exe";
pub const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_RELEASE_ZIP: u64 = 256 * 1024 * 1024;
const MAX_RELEASE_MEMBER: u64 = 128 * 1024 * 1024;
/// The release metadata and the checksums file are small.
const MAX_RELEASE_JSON: u64 = 4 * 1024 * 1024;
const MAX_CHECKSUMS: u64 = 64 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_name: String,
    pub release_url: String,
    pub notes: String,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub checksums_url: Option<String>,
    /// Which release host this came from ("GitHub").
    pub source: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub stage: String,
    pub message: String,
    pub bytes: u64,
    pub total: Option<u64>,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: String,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_prerelease(&self.pre, &other.pre),
            })
    }
}

/// Orders two non-empty pre-release strings by SemVer 2.0.0 rule 11.4:
/// dot-separated identifiers are compared left to right, numeric identifiers
/// compare by value (so `beta.2 < beta.10`), numeric identifiers sort below
/// alphanumeric ones, alphanumeric identifiers compare in ASCII order, and
/// when one list is a prefix of the other the shorter list sorts first
/// (`alpha < alpha.1`).
fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = compare_identifier(x, y);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn compare_identifier(a: &str, b: &str) -> Ordering {
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    match (numeric(a), numeric(b)) {
        (true, true) => {
            // Compare by value without parsing, so arbitrarily long numbers
            // cannot overflow. Leading zeros are not valid SemVer, but if a
            // tag has them they are ignored for the value and only break ties,
            // which keeps `Ord` consistent with the derived `Eq`.
            let x = a.trim_start_matches('0');
            let y = b.trim_start_matches('0');
            x.len()
                .cmp(&y.len())
                .then_with(|| x.cmp(y))
                .then_with(|| a.cmp(b))
        }
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    // Build metadata (`+...`) carries no precedence in SemVer, so drop it.
    let stripped = stripped.split_once('+').map_or(stripped, |(v, _)| v);
    let (core, pre) = match stripped.split_once('-') {
        Some((c, p)) => (c, p.to_owned()),
        None => (stripped, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

fn parse_checksum(contents: &str, filename: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next().unwrap_or("").trim_start_matches('*');
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && (name.eq_ignore_ascii_case(filename)
                || Path::new(name)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(filename)))
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn allowed_update_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    matches!(
        host,
        "api.github.com"
            | "github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "uploads.github.com"
    )
}

/// `what` failed, with a stable reason and no URL (`runtimes::transfer_problem`).
fn network(what: &str, error: &(dyn std::error::Error + 'static)) -> anyhow::Error {
    anyhow!("{what}. {}", crate::runtimes::transfer_problem(error))
}

fn http_client(timeout: Duration) -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .user_agent(format!("BEER-Launcher/{CURRENT_VERSION}"))
        .build()
        .context("Creating HTTP client for updater")
}

/// The old launcher can still be running when the new one starts, so its
/// backup is deleted on the next start instead, and only when it really is a
/// Beer launcher: any other `.old` file beside it is left alone.
pub fn cleanup_old_launcher() {
    if let Ok(exe) = std::env::current_exe() {
        cleanup_backup(&append_suffix(&exe, ".old"));
        // Earlier launchers staged the new launcher here.
        cleanup_backup(&append_suffix(&exe, ".new"));
    }
}

fn cleanup_backup(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.is_file()
        && meta.len() <= MAX_RELEASE_MEMBER
        && let Ok(bytes) = fs::read(path)
        && launcher_backup(&bytes)
    {
        let _ = fs::remove_file(path);
    }
}

fn contains(bytes: &[u8], word: &[u8]) -> bool {
    bytes.windows(word.len()).any(|window| window == word)
}

/// A suffix alone does not make a file a launcher backup. The runner carries
/// a build ID too, so the launcher's config file name must be there as well.
fn launcher_backup(bytes: &[u8]) -> bool {
    contains(bytes, b"BEER-BUILD-ID:") && contains(bytes, b"launcher-config.json")
}

/// A response body, from an allowed host and within `limit` bytes.
fn response_text(response: reqwest::blocking::Response, limit: u64) -> Result<String> {
    ensure!(allowed_update_url(response.url().as_str()), "Unexpected release host");
    let mut text = String::new();
    response.take(limit + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= limit, "Release response exceeds size limit");
    Ok(text)
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// The latest release, from GitHub.
pub fn check() -> Result<UpdateInfo> {
    check_source(Source::GitHub).map_err(|github| anyhow!("Could not check for updates. GitHub: {github:#}"))
}

fn check_source(source: Source) -> Result<UpdateInfo> {
    let url = source.latest_api();
    let client = http_client(Duration::from_secs(20))?;
    let mut request = client.get(&url).header("Accept", "application/json");
    if source == Source::GitHub {
        request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
    }
    let name = source.name();
    let response = request
        .send()
        .map_err(|error| network(&format!("Could not check {name} for Beer updates"), &error))?;
    ensure!(
        response.status().is_success(),
        "{name} returned HTTP {}",
        response.status()
    );
    let body = response_text(response, MAX_RELEASE_JSON)
        .with_context(|| format!("Reading the {name} release response"))?;
    let release: GitHubRelease = serde_json::from_str(&body)
        .with_context(|| format!("Parsing the {name} release metadata"))?;
    let latest_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_owned();
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(ASSET_NAME));
    let checksums = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_NAME));
    let update_available = is_newer(CURRENT_VERSION, &latest_version) && asset.is_some();

    Ok(UpdateInfo {
        current_version: CURRENT_VERSION.to_owned(),
        latest_version,
        update_available,
        release_name: if release.name.trim().is_empty() {
            release.tag_name
        } else {
            release.name
        },
        release_url: if release.html_url.is_empty() {
            source.latest_page()
        } else {
            release.html_url
        },
        notes: release.body,
        asset_url: asset.map(|a| a.browser_download_url.clone()),
        asset_size: asset.map(|a| a.size),
        checksums_url: checksums.map(|a| a.browser_download_url.clone()),
        source: name.to_owned(),
    })
}

fn emit_progress(app: &AppHandle, stage: &str, message: impl Into<String>, bytes: u64, total: Option<u64>) {
    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            stage: stage.to_owned(),
            message: message.into(),
            bytes,
            total,
        },
    );
}

fn download_verified_zip(
    app: &AppHandle,
    client: &Client,
    info: &UpdateInfo,
    dir: &Path,
) -> Result<NamedTempFile> {
    let asset_url = info
        .asset_url
        .as_deref()
        .context("Release is missing beer-win64.zip")?;
    ensure!(
        allowed_update_url(asset_url),
        "Refusing download from an unknown host"
    );

    let checksums_url = info
        .checksums_url
        .as_deref()
        .context("Release is missing SHA256SUMS.txt — cannot verify update integrity")?;
    ensure!(
        allowed_update_url(checksums_url),
        "Refusing checksums from an unknown host"
    );

    emit_progress(
        app,
        "checking",
        format!("Fetching checksums for v{}…", info.latest_version),
        0,
        info.asset_size,
    );
    let sums_resp = client
        .get(checksums_url)
        .send()
        .map_err(|error| network("Could not download SHA256SUMS.txt", &error))?;
    ensure!(
        sums_resp.status().is_success(),
        "SHA256SUMS.txt download returned HTTP {}",
        sums_resp.status()
    );
    let sums_text = response_text(sums_resp, MAX_CHECKSUMS).context("Reading SHA256SUMS.txt")?;
    let expected_hash = parse_checksum(&sums_text, ASSET_NAME)
        .with_context(|| format!("SHA256SUMS.txt did not contain a SHA-256 entry for {ASSET_NAME}"))?;

    emit_progress(
        app,
        "downloading",
        format!("Downloading Beer v{}…", info.latest_version),
        0,
        info.asset_size,
    );
    let mut response = client
        .get(asset_url)
        .send()
        .map_err(|error| network("Could not download beer-win64.zip", &error))?;
    ensure!(
        response.status().is_success(),
        "Update download returned HTTP {}",
        response.status()
    );
    // Redirects too must end on a release host.
    ensure!(allowed_update_url(response.url().as_str()), "Unexpected download host");
    let total = response.content_length().or(info.asset_size);
    if let Some(len) = total {
        ensure!(len <= MAX_RELEASE_ZIP, "Update archive exceeds size limit");
    }

    let mut temp = NamedTempFile::new_in(dir)
        .or_else(|_| NamedTempFile::new())
        .context("Creating temporary download file")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut downloaded = 0u64;
    let mut last_emit = Instant::now();
    loop {
        let n = response
            .read(&mut buffer)
            .map_err(|error| network("Could not download beer-win64.zip", &error))?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        ensure!(
            downloaded <= MAX_RELEASE_ZIP,
            "Update archive exceeded size limit"
        );
        hasher.update(&buffer[..n]);
        temp.write_all(&buffer[..n])
            .context("Writing update archive")?;
        if last_emit.elapsed() >= Duration::from_millis(100) {
            emit_progress(
                app,
                "downloading",
                format!("Downloading Beer v{}…", info.latest_version),
                downloaded,
                total,
            );
            last_emit = Instant::now();
        }
    }
    if let Some(expected) = info.asset_size.filter(|size| *size > 0) {
        ensure!(downloaded == expected, "Release size differs from the published metadata");
    }
    temp.flush().context("Flushing update archive")?;
    temp.as_file_mut().seek(SeekFrom::Start(0))?;

    emit_progress(
        app,
        "verifying",
        "Verifying SHA-256 checksum…",
        downloaded,
        total,
    );
    let actual_hash = format!("{:x}", hasher.finalize());
    ensure!(
        actual_hash.eq_ignore_ascii_case(&expected_hash),
        "SHA-256 mismatch for {ASSET_NAME}: expected {expected_hash}, got {actual_hash}"
    );

    Ok(temp)
}

/// Relative path allowed to be extracted from a Beer release archive.
/// Never touches `data/`, `cache/`, runtime DLL folders, `launcher-config.json`, or game files.
fn allowed_release_entry(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if !parts.iter().all(|part| plain_name(part)) {
        return None;
    }
    let allowed = match parts.as_slice() {
        [name] => matches!(*name, CORE | LAUNCHER | "LICENSE" | "README.md" | "README.txt" | "CHANGELOG.md"),
        ["licenses", file] => file.ends_with(".txt"),
        ["scripts", file] => file.ends_with(".ps1"),
        // Linux (experimental): its scripts and guide, kept current by each update.
        ["linux", file] => file.ends_with(".sh") || *file == "README.md",
        ["shader-replace", file] => crate::pcsetup::release_shader_name(file) || *file == crate::pcsetup::SHADER_SUMS,
        // The optional trainer menu: its two files, nothing else in that folder.
        [crate::trainer::DIR, file] => matches!(*file, crate::trainer::HOST | crate::trainer::MENU),
        _ => false,
    };
    allowed.then(|| parts.iter().collect())
}

/// One path part Windows reads as written: no `.` or `..`, no trailing dot or
/// space (Windows drops them, so `beer.exe.` would be `beer.exe`), no `:`
/// (an alternate data stream) or other reserved character, and no device
/// name such as `NUL`, `CONOUT$` or `COM1.txt`.
fn plain_name(part: &str) -> bool {
    if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) {
        return false;
    }
    if part.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\')) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ').to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.chars().count() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.chars().last().is_some_and(|c| c.is_ascii_digit() || matches!(c, '\u{b9}' | '\u{b2}' | '\u{b3}')));
    !device
}

#[cfg(test)]
fn apply_archive(archive_file: File, install_dir: &Path) -> Result<Option<Vec<u8>>> {
    let package = install::unpack(archive_file)?;
    let launcher = package.launcher().map(<[u8]>::to_vec);
    install::apply(package, install_dir, None, |_| Ok(()))?;
    Ok(launcher)
}

/// Shutdown and the file changes of an install claim one lock, so a close
/// cannot land halfway through an install or its restore, and an install
/// cannot start once closing has begun. The window thread never waits on it.
#[derive(Default)]
struct CloseGate(std::sync::Mutex<bool>);

impl CloseGate {
    fn begin_close(&self) -> bool {
        match self.0.try_lock() {
            Ok(mut closing) => {
                *closing = true;
                true
            }
            Err(std::sync::TryLockError::WouldBlock) => false,
            Err(std::sync::TryLockError::Poisoned(_)) => true,
        }
    }

    fn begin_install(&self) -> Result<std::sync::MutexGuard<'_, bool>> {
        let closing = self.0.try_lock().map_err(|_| anyhow!("Another update is in progress"))?;
        ensure!(!*closing, "Beer is closing");
        Ok(closing)
    }
}

static CLOSE_GATE: CloseGate = CloseGate(std::sync::Mutex::new(false));

/// Whether the window may close now: not while an update moves files.
pub fn begin_close() -> bool {
    CLOSE_GATE.begin_close()
}

/// Where an update installs: beside the chosen beer.exe, or beside the
/// launcher when none is chosen. Checked again after the download.
struct UpdateTarget<'a> {
    current: &'a Path,
    selected: &'a Path,
}

impl UpdateTarget<'_> {
    fn root(&self) -> Result<PathBuf> {
        let exe = if self.selected.as_os_str().is_empty() {
            self.current
        } else {
            // An update always writes beer.exe: a runner by another name
            // would stay old while only the launcher changes.
            ensure!(
                self.selected.file_name().is_some_and(|name| name.eq_ignore_ascii_case(CORE)),
                "Select the Beer executable (beer.exe)"
            );
            crate::config::validate_path("beerExe", self.selected)?;
            self.selected
        };
        let dir = exe
            .parent()
            .filter(|dir| dir.is_absolute() && dir.is_dir())
            .context("Could not determine Beer install directory")?;
        Ok(dir.canonicalize()?)
    }

    fn apply(&self, original_root: &Path, package: install::Package, launch: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        // The runner can change while downloading; a junction can now point
        // at another, equally valid install. Write only where it was checked.
        ensure!(self.root()? == original_root, "Could not determine Beer install directory");
        // The running launcher is replaced too. Start it again, so a portable
        // or renamed launcher keeps its own folder and deletes its backup.
        install::apply(package, original_root, Some(self.current), |_| launch(self.current))
    }
}

/// Download, SHA-256 verify, install and relaunch Beer from the latest GitHub Release.
/// Downloads, checks and installs the newest release, then restarts the
/// launcher. `before_install` runs once the download is verified, before a
/// file is replaced (the save backup).
pub fn install_and_restart(
    app: &AppHandle,
    core_exe: &Path,
    before_install: impl FnOnce() -> Result<()>,
) -> Result<UpdateInfo> {
    let info = check()?;
    if !info.update_available {
        bail!("Beer v{} is already up to date", info.current_version);
    }

    let current_exe = std::env::current_exe().context("Locating current launcher executable")?;
    let target = UpdateTarget { current: &current_exe, selected: core_exe };
    let install_dir = target.root()?;

    let client = http_client(Duration::from_secs(300))?;
    let temp = download_verified_zip(app, &client, &info, &install_dir)?;
    let archive = temp.reopen().context("Reopening downloaded update archive")?;
    let package = install::unpack(archive)?;
    before_install()?;

    let transaction = CLOSE_GATE.begin_install()?;
    emit_progress(app, "installing", format!("Installing Beer v{}…", info.latest_version), 0, None);
    target.apply(&install_dir, package, |exe| {
        emit_progress(app, "restarting", format!("Updated to v{} — restarting Beer…", info.latest_version), 0, None);
        process::command(exe)
            // It waits for this launcher to end (one launcher at a time).
            .env(crate::RELAUNCHED_ENV, "1")
            .spawn()
            .with_context(|| format!("Relaunching {}", exe.display()))?;
        Ok(())
    })?;
    drop(temp);
    drop(transaction);
    app.exit(0);
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    #[test]
    fn semver_ordering_handles_v_prefix_and_prereleases() {
        assert!(is_newer("0.1.1", "0.2.0"));
        assert!(is_newer("0.1.1", "v0.2.0"));
        assert!(is_newer("0.2.9", "0.2.10"));
        assert!(is_newer("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.1.9"));
        assert!(!is_newer("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer("0.2.0", "not-a-version"));
    }

    #[test]
    fn prerelease_numbers_compare_by_value() {
        assert!(is_newer("0.6.0-beta.2", "0.6.0-beta.10"));
        assert!(!is_newer("0.6.0-beta.10", "0.6.0-beta.2"));
        assert!(is_newer("0.6.0-rc.9", "0.6.0-rc.11"));
        assert!(is_newer("1.0.0-1", "1.0.0-2"));
        assert!(is_newer("1.0.0-9", "1.0.0-10"));
        assert!(!is_newer("0.6.0-beta.10", "0.6.0-beta.10"));
        // Longer than u64 can hold: still compared by value, no overflow.
        assert!(is_newer(
            "1.0.0-alpha.99999999999999999999998",
            "1.0.0-alpha.99999999999999999999999"
        ));
    }

    #[test]
    fn prerelease_ordering_follows_semver_spec_example() {
        // The precedence chain from SemVer 2.0.0, section 11.4.
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for (i, older) in chain.iter().enumerate() {
            for newer in &chain[i + 1..] {
                assert!(
                    is_newer(older, newer),
                    "{newer} should be newer than {older}"
                );
                assert!(
                    !is_newer(newer, older),
                    "{older} should not be newer than {newer}"
                );
            }
        }
    }

    #[test]
    fn build_metadata_is_ignored_for_ordering() {
        assert!(!is_newer("0.6.0", "0.6.0+build.5"));
        assert!(!is_newer("0.6.0+build.5", "0.6.0"));
        assert!(is_newer("0.6.0-beta.2+abc", "0.6.0-beta.10+abc"));
        assert!(is_newer("0.5.5+win64", "v0.6.0"));
    }

    #[test]
    fn parses_sha256sums_lines() {
        let hash = "6d8e088e9e26c112fccf49f4655b974637f537947412da59fe8942ec71a720ae";
        let text = format!("# release sums\n{hash}  beer-win64.zip\n");
        assert_eq!(parse_checksum(&text, ASSET_NAME).as_deref(), Some(hash));
        let star = format!("{} *dist/beer-win64.zip\n", hash.to_uppercase());
        assert_eq!(parse_checksum(&star, ASSET_NAME).as_deref(), Some(hash));
        assert_eq!(parse_checksum("badhash  beer-win64.zip", ASSET_NAME), None);
    }

    #[test]
    fn incomplete_release_does_not_touch_installed_files() {
        for (core, launcher) in [
            (None, Some("launcher")),
            (Some(""), Some("launcher")),
            (Some("new"), Some("")),
            (Some("new"), None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("beer.exe");
            let readme = dir.path().join("README.md");
            fs::write(&exe, b"installed").unwrap();
            fs::write(&readme, b"original").unwrap();
            let zip = tempfile::tempfile().unwrap();
            let mut writer = zip::ZipWriter::new(zip);
            let options = SimpleFileOptions::default();
            writer.start_file("README.md", options).unwrap();
            writer.write_all(b"update").unwrap();
            if let Some(bytes) = launcher {
                writer.start_file("beer-launcher.exe", options).unwrap();
                writer.write_all(bytes.as_bytes()).unwrap();
            }
            if let Some(bytes) = core {
                writer.start_file("beer.exe", options).unwrap();
                writer.write_all(bytes.as_bytes()).unwrap();
            }
            assert!(apply_archive(writer.finish().unwrap(), dir.path()).is_err());
            assert_eq!(fs::read(&exe).unwrap(), b"installed");
            assert_eq!(fs::read(&readme).unwrap(), b"original");
        }
    }

    #[test]
    fn archive_extraction_updates_release_files_and_preserves_user_data() {
        let dir = tempfile::tempdir().unwrap();
        let shaders = dir.path().join("shader-replace");
        fs::create_dir(&shaders).unwrap();
        // Shipped by this launcher's release and not by the new one: removed.
        let retired = [crate::pcsetup::SHIPPED_SHADERS[0]];
        // A release-style name Beer never shipped is the user's own.
        let unshipped = "fedcba9876543210.mesh.dxil";
        assert!(crate::pcsetup::SHIPPED_SHADERS.binary_search(&unshipped).is_err());
        let custom = ["notes.txt", "custom.dxil", "0123456789abcdef.pixel.dxil.bak", "not-a-valid-hash.pixel.dxil", unshipped];
        for name in retired.into_iter().chain(custom) {
            fs::write(shaders.join(name), b"old").unwrap();
        }
        let data_dir = dir.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let save_file = data_dir.join("settings.ini");
        fs::write(&save_file, b"heat_haze=off\n").unwrap();

        let zip_path = dir.path().join("release.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("beer.exe", opts).unwrap();
            zw.write_all(b"NEW-BEER-CORE").unwrap();
            zw.start_file("beer-launcher.exe", opts).unwrap();
            zw.write_all(b"NEW-LAUNCHER").unwrap();
            zw.start_file("shader-replace/0123456789abcdef.pixel.dxil", opts)
                .unwrap();
            zw.write_all(b"SHADER").unwrap();
            // Disallowed entries (traversal and user data) must be ignored.
            zw.start_file("../escape.txt", opts).unwrap();
            zw.write_all(b"NOPE").unwrap();
            zw.start_file("data/settings.ini", opts).unwrap();
            zw.write_all(b"OVERWRITE").unwrap();
            zw.finish().unwrap();
        }

        let launcher = apply_archive(File::open(&zip_path).unwrap(), dir.path()).unwrap();
        assert_eq!(launcher.as_deref(), Some(b"NEW-LAUNCHER".as_slice()));
        assert_eq!(fs::read(dir.path().join("beer.exe")).unwrap(), b"NEW-BEER-CORE");
        assert_eq!(
            fs::read(dir.path().join("shader-replace/0123456789abcdef.pixel.dxil")).unwrap(),
            b"SHADER"
        );
        // User data untouched!
        for name in custom {
            assert_eq!(fs::read(shaders.join(name)).unwrap(), b"old", "{name}");
        }
        for name in retired {
            assert!(!shaders.join(name).exists(), "{name}");
        }
        assert_eq!(fs::read(&save_file).unwrap(), b"heat_haze=off\n");
        assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    }

    #[test]
    fn cleanup_leaves_unrelated_backups_and_runners_untouched() {
        let folder = tempfile::tempdir().unwrap();
        let old = folder.path().join("beer-launcher.exe.old");
        let runner = b"MZ...BEER-BUILD-ID:123456789abc-20261212000000;";
        for data in [b"manual backup".as_slice(), runner.as_slice()] {
            fs::write(&old, data).unwrap();
            cleanup_backup(&old);
            assert_eq!(fs::read(&old).unwrap(), data);
        }
        fs::write(&old, [runner.as_slice(), b"launcher-config.json"].concat()).unwrap();
        cleanup_backup(&old);
        assert!(!old.exists());
    }

    #[test]
    fn closing_during_a_download_prevents_a_late_install() {
        let gate = CloseGate::default();
        assert!(gate.begin_close());
        assert!(gate.begin_install().is_err());
    }

    #[test]
    fn close_is_blocked_through_install_and_restore_but_released_on_error() {
        let gate = CloseGate::default();
        let failed = (|| -> Result<()> {
            let _guard = gate.begin_install()?;
            assert!(!gate.begin_close());
            assert!(gate.begin_install().is_err());
            assert!(!gate.begin_close());
            bail!("install failure")
        })();
        assert!(failed.is_err());
        assert!(gate.begin_close());
    }

    #[test]
    fn release_allowlist_excludes_windows_aliases() {
        for path in [
            "beer.exe.",
            "beer-launcher.exe ",
            "beer.exe:stream",
            "scripts/get-runtimes.ps1:stream",
            "scripts./get-runtimes.ps1",
            "scripts/get-runtimes.ps1.",
            "scripts/NUL",
            "scripts/nul.ps1",
            "licenses/CONOUT$",
            "licenses/COM1.txt",
            "licenses/LPT\u{b9}.txt",
            "scripts/.. /beer.exe",
            "scripts/sub/get-runtimes.ps1",
            "licenses/../beer.exe",
            "shader-replace/0123456789abcdef.pixel.dxil ",
            "shader-replace/LPT9.dxil",
            "shader-replace/0123456789abcdef.pixel.dxil::$DATA",
            "shader-replace./0123456789abcdef.pixel.dxil",
            "shader-replace/nested/0123456789abcdef.pixel.dxil",
            "data/settings.ini",
            "launcher-config.json",
            "trainer/AshleysUtils.ini",
            "trainer/other.dll",
            "trainer/sub/ViceHook.dll",
        ] {
            assert!(allowed_release_entry(path).is_none(), "{path:?}");
        }
        for path in [
            r".\scripts\get-runtimes.ps1",
            "beer.exe",
            "README.txt",
            "licenses/D3D12MA-LICENSE.txt",
            "shader-replace/0123456789abcdef.pixel.dxil",
            "shader-replace/SHA256SUMS.txt",
            "trainer/ViceHook.dll",
            "trainer/AshleysUtils.asi",
        ] {
            assert!(allowed_release_entry(path).is_some(), "{path:?}");
        }
    }

    fn zip_of(members: &[(&str, &[u8])]) -> File {
        let mut writer = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in members {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap()
    }

    #[test]
    fn a_corrupt_late_zip_member_leaves_the_installed_release_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join("beer.exe");
        fs::write(&core, b"installed").unwrap();
        let file = zip_of(&[
            ("beer.exe", b"complete"),
            ("beer-launcher.exe", b"complete"),
            ("licenses/D3D12MA-LICENSE.txt", b"complete"),
        ]);
        let mut zip = ZipArchive::new(file).unwrap();
        let offset = zip.by_index(2).unwrap().data_start();
        let mut file = zip.into_inner();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(b"partial").unwrap();
        let error = apply_archive(file, dir.path()).unwrap_err();
        assert!(error.to_string().contains("D3D12MA-LICENSE.txt"), "{error:#}");
        assert_eq!(fs::read(core).unwrap(), b"installed");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn duplicate_entries_are_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join("beer.exe");
        fs::write(&core, b"installed").unwrap();
        // The same file twice once read as a Windows path.
        for second in ["./beer.exe", "licenses/NOTES.txt"] {
            let members: [(&str, &[u8]); 4] =
                [("beer.exe", b"one"), ("beer-launcher.exe", b"new"), ("licenses/Notes.txt", b"two"), (second, b"three")];
            let error = apply_archive(zip_of(&members), dir.path()).unwrap_err();
            assert!(error.to_string().contains("Duplicate"), "{second}: {error:#}");
            assert_eq!(fs::read(&core).unwrap(), b"installed");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    fn update_package() -> install::Package {
        install::unpack(zip_of(&[("beer.exe", b"replacement"), ("beer-launcher.exe", b"replacement")])).unwrap()
    }

    #[test]
    fn the_update_target_refuses_an_invalid_or_changed_runner_before_any_write() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let current = base.join("launcher.exe");
        let runner = base.join("beer.exe");
        let other = base.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(&current, b"launcher").unwrap();
        fs::write(&runner, b"original").unwrap();
        fs::write(other.join("game.exe"), b"unrelated").unwrap();
        fs::write(other.join(crate::config::GAME_EXE), b"the game").unwrap();
        let target = UpdateTarget { current: &current, selected: &runner };
        for path in [
            other.clone(),
            other.join("game.exe"),
            other.join(crate::config::GAME_EXE),
            other.join("renamed.exe"),
            "beer.exe".into(),
        ] {
            assert!(UpdateTarget { selected: &path, ..target }.root().is_err(), "{path:?}");
        }
        let root = target.root().unwrap();
        assert_eq!(root, base.canonicalize().unwrap());
        // A valid runner in another folder cannot authorize the first one.
        let changed = other.join("beer.exe");
        fs::write(&changed, b"other").unwrap();
        let redirected = UpdateTarget { selected: &changed, ..target };
        assert!(redirected.apply(&root, update_package(), |_| panic!("started")).is_err());
        assert_eq!(fs::read(&changed).unwrap(), b"other");
        assert_eq!(fs::read(&runner).unwrap(), b"original");
        // The runner removed or replaced by a folder while downloading.
        fs::remove_file(&runner).unwrap();
        assert!(target.apply(&root, update_package(), |_| panic!("started")).is_err());
        assert!(!runner.exists());
        fs::create_dir(&runner).unwrap();
        assert!(target.root().is_err());
        assert_eq!(fs::read(&current).unwrap(), b"launcher");
        assert!(!base.join("beer-launcher.exe").exists());
    }

    #[test]
    fn with_no_runner_chosen_a_renamed_launcher_updates_its_own_folder_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let current = base.join("renamed.exe");
        fs::write(&current, b"launcher").unwrap();
        let target = UpdateTarget { current: &current, selected: Path::new("") };
        let root = target.root().unwrap();
        target
            .apply(&root, update_package(), |exe| {
                assert_eq!(exe, current);
                assert_eq!(fs::read(append_suffix(exe, ".old")).unwrap(), b"launcher");
                assert_eq!(fs::read(exe).unwrap(), b"replacement");
                Ok(())
            })
            .unwrap();
        assert_eq!(fs::read(base.join("beer.exe")).unwrap(), b"replacement");
        assert_eq!(fs::read(base.join("beer-launcher.exe")).unwrap(), b"replacement");
        assert!(!base.join("launcher-config.json").exists());
    }

    #[test]
    fn allowed_github_hosts_rejects_untrusted_urls() {
        assert!(allowed_update_url(
            "https://github.com/readmet3xt-lab/Beer/releases/download/v0.9.0/beer-win64.zip"
        ));
        assert!(allowed_update_url(
            "https://objects.githubusercontent.com/abc/beer-win64.zip"
        ));
        assert!(!allowed_update_url("http://github.com/readmet3xt-lab/Beer"));
        assert!(!allowed_update_url("https://github.com.evil.example/x.zip"));
        assert!(!allowed_update_url("https://evil.example.com/beer-win64.zip"));
    }

}
