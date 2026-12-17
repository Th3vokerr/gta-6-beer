//! The shader cache's clean-up: at most once a day, in the background, the
//! launcher removes what no build of Beer will read again, and says what it
//! freed in the launcher's log. Off with Settings -> Advanced -> Clean old
//! shaders (`cleanCache`).
//!
//! Caches are add-only for the build in use, so this never touches:
//! - the shader set used last, nor any set used within [`GRACE`]. A set is
//!   one translator identity's entries, which no other translator can ask
//!   for (`beer_pipeline::sets` journals them); only entries listed in a
//!   set's journal are removed, so entries stored before the journal existed
//!   are kept;
//! - the pipeline folder used last, nor any used within [`GRACE`], nor the
//!   plain `blobs` folder (the only one on Windows). The other `blobs-*`
//!   folders hold the pipelines of another driver or vkd3d-proton build.
//!
//! Older ones go after [`GRACE`] unused, or sooner, oldest first, when the
//! shaders and pipelines together pass [`CAP`] (still never within
//! [`MIN_AGE`] of their last use). Temporary files that a stopped run left
//! behind go after a day.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::Result;

/// Unused this long, an old set or pipeline folder is removed.
pub const GRACE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Over this many bytes of shaders and pipelines, old sets and folders go
/// sooner, oldest first.
pub const CAP: u64 = 16 << 30;
/// Nothing used more recently than this is removed for the cap.
pub const MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the clean-up runs.
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// The file in the launcher's folder with the time of the last clean-up.
const STAMP: &str = "cache-clean.stamp";

/// The journal folder under `shaders` (`beer_pipeline::sets::DIR`).
const SETS: &str = ".sets";
/// The last-use file of a pipeline folder (`beer_gpu::pipeline::blobs`).
const LAST_USED: &str = ".last-used";

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub sets: usize,
    pub folders: usize,
    pub temporary: usize,
    pub freed: u64,
}

impl Report {
    pub fn summary(&self) -> Option<String> {
        if self.sets + self.folders + self.temporary == 0 {
            return None;
        }
        let mut parts = Vec::new();
        if self.sets > 0 {
            parts.push(format!("{} old shader set(s)", self.sets));
        }
        if self.folders > 0 {
            parts.push(format!("{} old driver pipeline folder(s)", self.folders));
        }
        if self.temporary > 0 {
            parts.push(format!("{} leftover temporary file(s)", self.temporary));
        }
        Some(format!(
            "Shader cache clean-up: removed {}, freed {:.1} GB.",
            parts.join(", "),
            self.freed as f64 / f64::from(1u32 << 30)
        ))
    }
}

/// One removable thing: a set or a pipeline folder.
#[derive(Debug)]
enum Candidate {
    Set { keys: PathBuf, used: PathBuf },
    Folder(PathBuf),
}

struct Item {
    what: Candidate,
    last_used: SystemTime,
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn newest(times: impl IntoIterator<Item = Option<SystemTime>>) -> SystemTime {
    times.into_iter().flatten().max().unwrap_or(SystemTime::UNIX_EPOCH)
}

fn is_hex(name: &str, len: usize) -> bool {
    name.len() == len && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The bytes under `dir`, every file at any depth.
fn size_of(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => size_of(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// The entry files a set's journal lists, 32 bytes a key (a partial record
/// at the end, from a run that stopped mid-write, is left out).
fn listed(shaders: &Path, keys: &Path) -> Vec<PathBuf> {
    let mut bytes = Vec::new();
    if fs::File::open(keys).and_then(|mut f| f.read_to_end(&mut bytes)).is_err() {
        return Vec::new();
    }
    let mut paths: Vec<PathBuf> = bytes
        .chunks_exact(32)
        .map(|key| {
            let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
            shaders.join(&hex[..2]).join(&hex[2..])
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// The shader sets in `shaders/.sets`, each with its last use.
fn sets(shaders: &Path) -> Vec<Item> {
    let dir = shaders.join(SETS);
    let Ok(entries) = fs::read_dir(&dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".keys").or_else(|| name.strip_suffix(".used"))?;
            is_hex(stem, 64).then(|| stem.to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|stem| {
            let keys = dir.join(format!("{stem}.keys"));
            let used = dir.join(format!("{stem}.used"));
            Item { last_used: newest([modified(&keys), modified(&used)]), what: Candidate::Set { keys, used } }
        })
        .collect()
}

/// The `blobs*` folders under `pipelines`, each with its last use.
/// Returns them with whether each may ever be removed (`blobs` may not).
fn folders(pipelines: &Path) -> Vec<(Item, bool)> {
    let Ok(entries) = fs::read_dir(pipelines) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let removable = match name.strip_prefix("blobs") {
                Some("") => false,
                Some(rest) => rest == "-pix" || rest.strip_prefix('-').is_some_and(|host| is_hex(host, 16)),
                None => return None,
            };
            let path = entry.path();
            // A folder of a build without the last-use file: the newest of
            // its own time and its shards' (a written entry changes those).
            let shards = fs::read_dir(&path)
                .map(|list| list.flatten().filter_map(|e| e.metadata().and_then(|m| m.modified()).ok()).collect::<Vec<_>>())
                .unwrap_or_default();
            let last_used = newest(
                [modified(&path.join(LAST_USED)), modified(&path)].into_iter().chain(shards.into_iter().map(Some)),
            );
            Some((Item { last_used, what: Candidate::Folder(path) }, removable))
        })
        .collect()
}

fn remove(item: &Item, shaders: &Path) -> u64 {
    match &item.what {
        Candidate::Set { keys, used } => {
            let mut freed = 0;
            for path in listed(shaders, keys) {
                let len = fs::metadata(&path).map_or(0, |m| m.len());
                if fs::remove_file(&path).is_ok() {
                    freed += len;
                }
            }
            let _ = fs::remove_file(keys);
            let _ = fs::remove_file(used);
            freed
        }
        Candidate::Folder(path) => {
            let size = size_of(path);
            let _ = fs::remove_dir_all(path);
            size - size_of(path).min(size)
        }
    }
}

/// Leftover temporary files older than [`MIN_AGE`] in the shard folders of
/// `dir`: `.tmp-*` (shader entries) and `*.tmp` (pipeline entries). A
/// running build's own are younger.
fn temporary(dir: &Path, now: SystemTime, report: &mut Report) {
    let Ok(shards) = fs::read_dir(dir) else { return };
    for shard in shards.flatten() {
        let name = shard.file_name();
        if !shard.file_type().is_ok_and(|kind| kind.is_dir()) || !name.to_str().is_some_and(|n| is_hex(n, 2)) {
            continue;
        }
        let Ok(files) = fs::read_dir(shard.path()) else { continue };
        for file in files.flatten() {
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if !(name.starts_with(".tmp-") || name.ends_with(".tmp")) {
                continue;
            }
            let Ok(meta) = file.metadata() else { continue };
            let old = meta.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age >= MIN_AGE);
            if meta.is_file() && old && fs::remove_file(file.path()).is_ok() {
                report.temporary += 1;
                report.freed += meta.len();
            }
        }
    }
}

/// [`clean_unless`] with nothing to stop it (the tests').
#[cfg(test)]
pub fn clean(cache_dir: &Path, now: SystemTime, cap: u64) -> Report {
    clean_unless(cache_dir, now, cap, || false)
}

/// Cleans the cache at `cache_dir` as of `now` (see the module's notes),
/// stopping before the next removal once `stop` says so (Play started: the
/// game reads the cache).
pub fn clean_unless(cache_dir: &Path, now: SystemTime, cap: u64, stop: impl Fn() -> bool) -> Report {
    let shaders = cache_dir.join("shaders");
    let pipelines = cache_dir.join("pipelines");
    let mut report = Report::default();
    let age = |item: &Item| now.duration_since(item.last_used).unwrap_or_default();

    // The set used last and the pipeline folder used last always stay.
    let mut candidates: Vec<Item> = Vec::new();
    let mut sets = sets(&shaders);
    sets.sort_by_key(|item| item.last_used);
    sets.pop();
    let mut folders = folders(&pipelines);
    folders.sort_by_key(|(item, _)| item.last_used);
    folders.pop();
    candidates.extend(sets);
    candidates.extend(folders.into_iter().filter(|(_, removable)| *removable).map(|(item, _)| item));

    let mut kept = Vec::new();
    for item in candidates {
        if stop() {
            return report;
        }
        if age(&item) >= GRACE {
            report.freed += remove(&item, &shaders);
            match item.what {
                Candidate::Set { .. } => report.sets += 1,
                Candidate::Folder(_) => report.folders += 1,
            }
        } else {
            kept.push(item);
        }
    }
    let mut total = size_of(&shaders) + size_of(&pipelines);
    if total > cap {
        kept.sort_by_key(|item| item.last_used);
        for item in kept {
            if total <= cap || stop() {
                break;
            }
            if age(&item) < MIN_AGE {
                continue;
            }
            let freed = remove(&item, &shaders);
            total = total.saturating_sub(freed);
            report.freed += freed;
            match item.what {
                Candidate::Set { .. } => report.sets += 1,
                Candidate::Folder(_) => report.folders += 1,
            }
        }
    }

    if stop() {
        return report;
    }
    temporary(&shaders, now, &mut report);
    if let Ok(list) = fs::read_dir(&pipelines) {
        for folder in list.flatten() {
            if folder.file_name().to_str().is_some_and(|n| n.starts_with("blobs")) {
                temporary(&folder.path(), now, &mut report);
            }
        }
    }
    report
}

/// Whether a day has passed since the last clean-up (by the stamp in
/// `base`); if so, the stamp is set to `now`.
pub fn due(base: &Path, now: SystemTime) -> Result<bool> {
    let stamp = base.join(STAMP);
    let last = fs::read_to_string(&stamp)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
    if last.is_some_and(|last| now.duration_since(last).is_ok_and(|since| since < INTERVAL)) {
        return Ok(false);
    }
    let secs = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    fs::create_dir_all(base)?;
    fs::write(stamp, secs.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn set_time(path: &Path, time: SystemTime) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    /// Writes the entries of set `id` (one byte, repeated) and its journal,
    /// last used at `used`. Returns the entry paths.
    fn make_set(shaders: &Path, id: u8, entries: u8, used: SystemTime) -> Vec<PathBuf> {
        let sets = shaders.join(SETS);
        fs::create_dir_all(&sets).unwrap();
        let mut keys = Vec::new();
        let mut paths = Vec::new();
        for n in 0..entries {
            let mut key = [id; 32];
            key[31] = n;
            let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
            let path = shaders.join(&hex[..2]).join(&hex[2..]);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![id; 1000]).unwrap();
            keys.extend_from_slice(&key);
            paths.push(path);
        }
        let stem: String = [id; 32].iter().map(|b| format!("{b:02x}")).collect();
        let (journal, marker) = (sets.join(format!("{stem}.keys")), sets.join(format!("{stem}.used")));
        fs::write(&journal, keys).unwrap();
        fs::write(&marker, "0").unwrap();
        set_time(&journal, used);
        set_time(&marker, used);
        paths
    }

    fn make_folder(pipelines: &Path, name: &str, used: SystemTime) -> PathBuf {
        let dir = pipelines.join(name);
        fs::create_dir_all(dir.join("ab")).unwrap();
        fs::write(dir.join("ab").join("cdef"), vec![0; 1000]).unwrap();
        fs::write(dir.join(LAST_USED), "0").unwrap();
        set_time(&dir.join(LAST_USED), used);
        // Only the last-use file is dated: the folder's own time is the
        // test's start, which the test's `now` lies a month after.
        dir
    }

    #[test]
    fn the_set_used_last_is_never_removed_however_old_or_large() {
        let temp = tempfile::tempdir().unwrap();
        let shaders = temp.path().join("shaders");
        let now = SystemTime::now();
        let current = make_set(&shaders, 0xcc, 3, now - 400 * DAY);
        let older = make_set(&shaders, 0x0d, 2, now - 500 * DAY);
        // Unlisted entries (stored before the journal existed) stay.
        let unlisted = shaders.join("ee").join("ff");
        fs::create_dir_all(unlisted.parent().unwrap()).unwrap();
        fs::write(&unlisted, b"x").unwrap();
        // Over a cap of 0 bytes, too.
        let report = clean(temp.path(), now, 0);
        assert!(current.iter().all(|p| p.is_file()), "the current set lost an entry");
        assert!(older.iter().all(|p| !p.exists()));
        assert!(unlisted.is_file());
        assert_eq!(report.sets, 1);
        assert_eq!(report.freed, 2000);
        // Run again: still only the current set, untouched.
        assert_eq!(clean(temp.path(), now, 0), Report::default());
        assert!(current.iter().all(|p| p.is_file()));
    }

    #[test]
    fn a_set_used_within_the_grace_stays_under_the_cap() {
        let temp = tempfile::tempdir().unwrap();
        let shaders = temp.path().join("shaders");
        let now = SystemTime::now();
        let current = make_set(&shaders, 0xcc, 1, now);
        let recent = make_set(&shaders, 0x0d, 1, now - 13 * DAY);
        let stale = make_set(&shaders, 0x0e, 1, now - 15 * DAY);
        let report = clean(temp.path(), now, u64::MAX);
        assert!(current[0].is_file() && recent[0].is_file());
        assert!(!stale[0].exists());
        assert_eq!((report.sets, report.freed), (1, 1000));
        // Over the cap, the recent one goes, but not one used today.
        let today = make_set(&shaders, 0x0f, 1, now - DAY / 2);
        clean(temp.path(), now, 0);
        assert!(current[0].is_file() && today[0].is_file());
        assert!(!recent[0].exists());
    }

    #[test]
    fn pipeline_folders_keep_the_plain_one_and_the_one_used_last() {
        let temp = tempfile::tempdir().unwrap();
        let pipelines = temp.path().join("pipelines");
        // Folder times are the test's own (now): judge them from later.
        let now = SystemTime::now() + 30 * DAY;
        let plain = make_folder(&pipelines, "blobs", now - 300 * DAY);
        let current = make_folder(&pipelines, "blobs-00000000000000aa", now - 20 * DAY);
        let old = make_folder(&pipelines, "blobs-00000000000000bb", now - 200 * DAY);
        let other = make_folder(&pipelines, "unrelated", now - 300 * DAY);
        fs::write(pipelines.join("created-pipelines.bin"), b"list").unwrap();
        let report = clean(temp.path(), now, u64::MAX);
        assert!(plain.is_dir() && current.is_dir() && other.is_dir());
        assert!(pipelines.join("created-pipelines.bin").is_file());
        assert!(!old.exists());
        assert_eq!(report.folders, 1);
    }

    #[test]
    fn leftover_temporary_files_go_after_a_day() {
        let temp = tempfile::tempdir().unwrap();
        let shard = temp.path().join("shaders").join("ab");
        fs::create_dir_all(&shard).unwrap();
        for name in [".tmp-1-2", "cdef.3.4.tmp", "cdef"] {
            fs::write(shard.join(name), b"x").unwrap();
        }
        let now = SystemTime::now();
        assert_eq!(clean(temp.path(), now, u64::MAX).temporary, 0);
        let report = clean(temp.path(), now + 2 * DAY, u64::MAX);
        assert_eq!(report.temporary, 2);
        assert!(shard.join("cdef").is_file());
    }

    #[test]
    fn it_runs_at_most_once_a_day() {
        let temp = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        assert!(due(temp.path(), now).unwrap());
        assert!(!due(temp.path(), now + DAY / 2).unwrap());
        assert!(due(temp.path(), now + DAY).unwrap());
    }

    #[test]
    fn the_summary_says_what_was_freed() {
        assert_eq!(Report::default().summary(), None);
        let report = Report { sets: 2, folders: 1, temporary: 0, freed: 3 << 30 };
        assert_eq!(
            report.summary().unwrap(),
            "Shader cache clean-up: removed 2 old shader set(s), 1 old driver pipeline folder(s), freed 3.0 GB."
        );
    }
}
