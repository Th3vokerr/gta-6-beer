//! Save backups beside the active saves, on the same drive:
//! `<data>/7952987A/saves-backup-<Unix nanoseconds>[-<reason>]`, each the
//! whole saves tree. Folders without a reason are the ones earlier versions
//! made before an import; they are listed and restorable, never removed.
//! Backups with a reason are pruned after a success: the newest [`KEEP`]
//! stay, and so does any made in the last day.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::save_import::{TITLE, copy_tree, install_or_restore, linked, story_slots};

const PREFIX: &str = "saves-backup-";
const KEEP: usize = 10;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Why a backup was made, the last part of its folder's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// The saves an import replaced.
    Import,
    /// The saves a restore replaced.
    Restore,
    /// Asked for with Back up now.
    Manual,
    /// Before an update or a move to another version.
    Update,
}

impl Reason {
    const ALL: [Reason; 4] = [Reason::Import, Reason::Restore, Reason::Manual, Reason::Update];

    fn tag(self) -> &'static str {
        match self {
            Reason::Import => "import",
            Reason::Restore => "restore",
            Reason::Manual => "manual",
            Reason::Update => "update",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    /// The folder's name; the launcher hands it back to restore it.
    pub id: String,
    /// Seconds since 1970.
    pub created: u64,
    /// Story save slots in it.
    pub slots: usize,
    /// `import`, `restore`, `manual` or `update`; `import` for the folders
    /// of earlier versions.
    pub reason: &'static str,
    #[serde(skip)]
    path: PathBuf,
}

/// The time and reason in a backup folder's name; `None` for any other name.
fn parse(id: &str) -> Option<(u64, Option<Reason>)> {
    let rest = id.strip_prefix(PREFIX)?;
    let (stamp, reason) = match rest.split_once('-') {
        Some((stamp, tag)) => (stamp, Some(Reason::ALL.into_iter().find(|r| r.tag() == tag)?)),
        None => (rest, None),
    };
    let nanos = stamp.parse::<u64>().ok()?;
    (nanos.to_string() == stamp).then_some((nanos, reason))
}

/// A plain directory (not a link); `false` when there is none.
fn regular_directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(m.is_dir() && !linked(&m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("Checking {}", path.display())),
    }
}

fn lookup(title: &Path, id: &str) -> Result<Backup> {
    // Checked before it is joined: the launcher never sends a path.
    let (nanos, reason) = parse(id).context("Invalid save backup.")?;
    let path = title.join(id);
    ensure!(regular_directory(&path)?, "That save backup no longer exists.");
    Ok(Backup {
        id: id.into(),
        created: nanos / 1_000_000_000,
        slots: story_slots(&path).0,
        reason: reason.unwrap_or(Reason::Import).tag(),
        path,
    })
}

/// The backups in `title`, newest first. A damaged one is left out, never
/// in the way of the others.
pub(crate) fn list(title: &Path) -> Result<Vec<Backup>> {
    if !regular_directory(title)? {
        return Ok(Vec::new());
    }
    let mut backups: Vec<Backup> = fs::read_dir(title)
        .with_context(|| format!("Reading {}", title.display()))?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|id| parse(id).is_some())
        .filter_map(|id| lookup(title, &id).ok())
        .collect();
    backups.sort_by_key(|b| std::cmp::Reverse(parse(&b.id).map(|(nanos, _)| nanos)));
    Ok(backups)
}

/// Removes old backups with a reason, past the newest [`KEEP`] and older
/// than a day; never `protected`, never one of an earlier version.
fn prune(title: &Path, now: Duration, protected: &str) -> Result<()> {
    for backup in list(title)?.into_iter().filter(|b| parse(&b.id).is_some_and(|(_, r)| r.is_some())).skip(KEEP) {
        let made = Duration::from_nanos(parse(&backup.id).map_or(0, |(nanos, _)| nanos));
        if backup.id != protected && now.saturating_sub(made) >= DAY {
            fs::remove_dir_all(&backup.path).with_context(|| format!("Removing {}", backup.path.display()))?;
        }
    }
    Ok(())
}

/// Prunes after a success; a failure to prune is not the operation's.
fn finish(title: &Path, kept: &str) {
    if let Ok(now) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)
        && let Err(error) = prune(title, now, kept)
    {
        eprintln!("Could not remove old save backups: {error:#}");
    }
}

/// A new backup folder's name, not taken yet.
fn new_id(title: &Path, reason: Reason) -> Result<String> {
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_nanos();
    let id = format!("{PREFIX}{stamp}-{}", reason.tag());
    ensure!(!title.join(&id).try_exists()?, "A backup was made at the same moment. Please try again.");
    Ok(id)
}

/// Copies the active saves into a new backup; the active saves stay as
/// they are. `None` when there are no saves.
pub(crate) fn snapshot(title: &Path, reason: Reason) -> Result<Option<Backup>> {
    let active = title.join("saves");
    if !regular_directory(&active)? {
        return Ok(None);
    }
    let id = new_id(title, reason)?;
    let staging = tempfile::tempdir_in(title)?;
    let staged = staging.path().join("saves");
    copy_tree(&active, &staged).with_context(|| format!("Backing up {}", active.display()))?;
    let path = title.join(&id);
    fs::rename(&staged, &path).with_context(|| format!("Creating the backup {}", path.display()))?;
    let backup = lookup(title, &id)?;
    finish(title, &backup.id);
    Ok(Some(backup))
}

/// Puts `staged` in place of the active saves, which become a backup for
/// `reason`; a failure puts them back. The backup's path, if there were
/// saves.
pub(crate) fn install(staged: &Path, title: &Path, reason: Reason) -> Result<Option<PathBuf>> {
    let active = title.join("saves");
    let backup = match fs::symlink_metadata(&active) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir() && !linked(&metadata),
                "Cannot replace {}. The active saves must be a regular directory.",
                active.display()
            );
            let id = new_id(title, reason)?;
            let backup = title.join(&id);
            fs::rename(&active, &backup).with_context(|| format!("Backing up {}", active.display()))?;
            Some((id, backup))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("Checking the current saves"),
    };
    install_or_restore(staged, &active, backup.as_ref().map(|(_, path)| path.as_path()))?;
    if let Some((id, _)) = &backup {
        finish(title, id);
    }
    Ok(backup.map(|(_, path)| path))
}

/// Makes backup `id` the active saves again. The backup stays; the saves it
/// replaces become a backup of their own.
pub(crate) fn restore(title: &Path, id: &str) -> Result<usize> {
    let backup = lookup(title, id)?;
    ensure!(backup.slots > 0, "That save backup holds no story saves.");
    let staging = tempfile::tempdir_in(title)?;
    let staged = staging.path().join("saves");
    copy_tree(&backup.path, &staged).with_context(|| format!("Copying the backup {}", backup.path.display()))?;
    let slots = story_slots(&staged).0;
    ensure!(slots == backup.slots, "That save backup changed while it was copied. Please try again.");
    install(&staged, title, Reason::Restore)?;
    Ok(slots)
}

/// Before an update or a move to another version: copies the active saves,
/// if the launcher's data folder has any, into an update backup.
pub(crate) fn before_update(base: &Path) -> Result<()> {
    let config = crate::config::Config::load(base)?;
    let dir = config.paths.data_dir;
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let title = crate::config::absolute(&dir)?.join(TITLE);
    snapshot(&title, Reason::Update).context("Backing up your saves before the update")?;
    Ok(())
}

/// The saves folder's parent in the data folder `data_dir`.
pub(crate) fn title(data_dir: &Path) -> Result<PathBuf> {
    Ok(crate::config::data_dir(data_dir)?.join(TITLE))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVE: &str = "profile/game/SARC0001/save";

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn only_backup_names_parse_and_old_folders_count_as_imports() {
        assert_eq!(parse("saves-backup-123"), Some((123, None)));
        assert_eq!(parse("saves-backup-123-manual"), Some((123, Some(Reason::Manual))));
        assert_eq!(parse("saves-backup-123-update"), Some((123, Some(Reason::Update))));
        for bad in ["saves-backup-", "saves-backup-0123", "saves-backup-12x", "saves-backup-1-other", "saves", "../x", "saves-backup-1/.."] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn snapshot_restore_and_list_keep_every_tree() {
        let temp = tempfile::tempdir().unwrap();
        let title = temp.path();
        assert!(snapshot(title, Reason::Manual).unwrap().is_none());
        write(&title.join("saves").join(SAVE), b"first");
        let first = snapshot(title, Reason::Manual).unwrap().unwrap();
        assert_eq!((first.slots, first.reason), (1, "manual"));
        assert_eq!(fs::read(title.join("saves").join(SAVE)).unwrap(), b"first");
        write(&title.join("saves").join(SAVE), b"second");
        assert_eq!(restore(title, &first.id).unwrap(), 1);
        assert_eq!(fs::read(title.join("saves").join(SAVE)).unwrap(), b"first");
        // The restored backup stays; the replaced saves are a backup of their own.
        let backups = list(title).unwrap();
        assert_eq!(backups.len(), 2);
        assert_eq!(backups[0].reason, "restore");
        assert_eq!(fs::read(backups[0].path.join(SAVE)).unwrap(), b"second");
        assert_eq!(fs::read(title.join(&first.id).join(SAVE)).unwrap(), b"first");
        assert!(restore(title, "../saves").is_err());
        assert!(restore(title, "saves-backup-1").is_err());
    }

    #[test]
    fn pruning_keeps_the_newest_the_recent_and_the_old_versions_folders() {
        let temp = tempfile::tempdir().unwrap();
        let title = temp.path();
        let make = |id: String| {
            write(&title.join(&id).join(SAVE), b"x");
            title.join(id)
        };
        let now = DAY * 30;
        let old = make(format!("{PREFIX}{}-manual", DAY.as_nanos()));
        let earlier_version = make(format!("{PREFIX}{}", (DAY * 2).as_nanos()));
        let recent = make(format!("{PREFIX}{}-update", (now - DAY + Duration::from_secs(1)).as_nanos()));
        for i in 0..KEEP {
            make(format!("{PREFIX}{}-import", (now + Duration::from_secs(i as u64)).as_nanos()));
        }
        prune(title, now, "").unwrap();
        assert!(!old.exists());
        assert!(earlier_version.exists() && recent.exists());
        prune(title, now + DAY * 2, "").unwrap();
        assert!(!recent.exists() && earlier_version.exists());
        assert_eq!(list(title).unwrap().len(), KEEP + 1);
    }
}
