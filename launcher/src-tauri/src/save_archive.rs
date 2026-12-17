//! Save backups as one .zip: export the active saves, and import an exported
//! (or hand-made) archive through the same staged, backed-up swap as a folder
//! import. The archive holds `saves/...`, the tree under `data\7952987A`.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::save_import::{TITLE, install_staged_saves, linked, plain_dir, story_slots};

/// An archive bigger than this (unpacked) is not a save backup.
const MAX_UNPACKED: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 200_000;
const NOTE_NAME: &str = "beer-saves.txt";
const NOTE: &str = "Beer save backup. To restore it, open the Beer launcher and choose Import saves.\r\n";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSummary {
    /// Story save slots in the active saves.
    pub slots: usize,
    /// Newest save, seconds since 1970 (0 when there is none).
    pub newest: u64,
}

fn active_saves(data_dir: &Path) -> Result<PathBuf> {
    Ok(crate::config::data_dir(data_dir)?.join(TITLE).join("saves"))
}

pub(crate) fn summary(data_dir: &Path) -> SaveSummary {
    let (slots, newest) = active_saves(data_dir).map_or((0, 0), |saves| story_slots(&saves));
    SaveSummary { slots, newest }
}

/// Writes every file of the active saves into `dest` (replaced whole, only
/// once the archive is complete).
pub(crate) fn export(data_dir: &Path, dest: &Path) -> Result<String> {
    let saves = active_saves(data_dir)?;
    ensure!(plain_dir(&saves) && story_slots(&saves).0 > 0, "There are no story saves to export yet.");
    let folder = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let saves_real = fs::canonicalize(&saves)?;
    ensure!(
        !fs::canonicalize(folder)?.starts_with(&saves_real),
        "Choose a place outside the saves folder for the backup."
    );

    let part = tempfile::NamedTempFile::new_in(folder).context("Creating the backup file")?;
    let mut zip = ZipWriter::new(part.reopen()?);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(NOTE_NAME, options)?;
    zip.write_all(NOTE.as_bytes())?;

    let mut files = 0u64;
    let mut pending = vec![(saves.clone(), String::from("saves"))];
    while let Some((dir, name)) = pending.pop() {
        zip.add_directory(format!("{name}/"), options)?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            let child = format!("{name}/{}", entry.file_name().to_string_lossy());
            if linked(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
                bail!("The saves hold a link or special file, which a backup cannot keep: {}", entry.path().display());
            }
            if metadata.is_dir() {
                pending.push((entry.path(), child));
            } else {
                zip.start_file(child, options)?;
                let mut source = File::open(entry.path()).with_context(|| format!("Reading {}", entry.path().display()))?;
                io::copy(&mut source, &mut zip)?;
                files += 1;
            }
        }
    }
    zip.finish()?.sync_all()?;
    part.persist(dest).map_err(|e| e.error).with_context(|| format!("Saving {}", dest.display()))?;
    Ok(format!("Exported {files} save files to {}.", dest.display()))
}

/// The path of an archive entry below its `saves` folder, or None for entries
/// outside one (such as the note). Rejects any entry that would leave it.
fn inside_saves(name: &Path) -> Result<Option<PathBuf>> {
    let parts: Vec<_> = name.components().collect();
    let Some(at) = parts
        .iter()
        .position(|c| matches!(c, Component::Normal(n) if n.eq_ignore_ascii_case("saves")))
    else {
        return Ok(None);
    };
    let mut rest = PathBuf::new();
    for part in &parts[at + 1..] {
        match part {
            Component::Normal(n) => rest.push(n),
            _ => bail!("The archive has an unsafe path: {}", name.display()),
        }
    }
    Ok(Some(rest))
}

/// Unpacks a save archive into a staging folder and swaps it in like a
/// folder import: the active saves are kept as a backup, never deleted.
pub(crate) fn import(archive: &Path, data_dir: &Path) -> Result<String> {
    let file = File::open(archive).with_context(|| format!("Opening {}", archive.display()))?;
    let mut zip = ZipArchive::new(file).context("This is not a .zip save backup")?;
    ensure!(zip.len() <= MAX_ENTRIES, "The archive holds too many files to be a save backup.");

    let title = crate::config::data_dir(data_dir)?.join(TITLE);
    fs::create_dir_all(&title)?;
    let staging = tempfile::tempdir_in(&title)?;
    let staged = staging.path().join("saves");
    fs::create_dir(&staged)?;

    let mut unpacked = 0u64;
    let mut files = 0u64;
    for i in 0..zip.len() {
        let mut member = zip.by_index(i).context("Reading the archive")?;
        let Some(name) = member.enclosed_name() else {
            bail!("The archive has an unsafe path: {}", member.name());
        };
        let Some(rest) = inside_saves(&name)? else { continue };
        let target = staged.join(&rest);
        if member.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        ensure!(!rest.as_os_str().is_empty(), "The archive has a file named saves.");
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&target)?;
        let left = MAX_UNPACKED.saturating_sub(unpacked);
        let copied = io::copy(&mut (&mut member).take(left + 1), &mut out)?;
        unpacked += copied;
        ensure!(unpacked <= MAX_UNPACKED, "The archive is too large to be a save backup.");
        files += 1;
    }
    ensure!(
        story_slots(&staged).0 > 0,
        "No story saves in {}. Choose a backup made with Export saves, or a zip of a saves folder.",
        archive.display()
    );

    let backup = install_staged_saves(&staged, &title)?;
    let note = backup.map_or_else(String::new, |path| {
        format!(" Your previous Beer saves were kept in {}.", path.display())
    });
    Ok(format!("Imported {files} save files.{note}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOT: &str = "profile/game/SARC0001/save";

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn data(root: &Path) -> PathBuf {
        let data = root.join("data");
        fs::create_dir_all(data.join(TITLE)).unwrap();
        data
    }

    #[test]
    fn export_then_import_round_trips_and_keeps_a_backup() {
        let one = tempfile::tempdir().unwrap();
        let from = data(one.path());
        write(&from.join(TITLE).join("saves").join(SLOT), b"story");
        let zip = one.path().join("backup.zip");
        let message = export(&from, &zip).unwrap();
        assert!(message.starts_with("Exported 1 save files"), "{message}");

        let two = tempfile::tempdir().unwrap();
        let to = data(two.path());
        write(&to.join(TITLE).join("saves").join(SLOT), b"older");
        let message = import(&zip, &to).unwrap();
        assert!(message.contains("kept in"), "{message}");
        assert_eq!(fs::read(to.join(TITLE).join("saves").join(SLOT)).unwrap(), b"story");
        assert_eq!(summary(&to).slots, 1);
    }

    #[test]
    fn nothing_to_export_is_an_error_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = data(dir.path());
        let zip = dir.path().join("backup.zip");
        assert!(export(&data, &zip).is_err());
        assert!(!zip.exists());
    }

    #[test]
    fn a_zip_without_story_saves_leaves_the_active_saves_alone() {
        let dir = tempfile::tempdir().unwrap();
        let data = data(dir.path());
        write(&data.join(TITLE).join("saves").join(SLOT), b"keep");
        let zip = dir.path().join("other.zip");
        let mut writer = ZipWriter::new(File::create(&zip).unwrap());
        writer.start_file("saves/readme.txt", SimpleFileOptions::default()).unwrap();
        writer.write_all(b"not a save").unwrap();
        writer.finish().unwrap();
        assert!(import(&zip, &data).is_err());
        assert_eq!(fs::read(data.join(TITLE).join("saves").join(SLOT)).unwrap(), b"keep");
    }

    #[test]
    fn a_hand_made_zip_of_the_title_folder_imports() {
        let dir = tempfile::tempdir().unwrap();
        let data = data(dir.path());
        let zip = dir.path().join("manual.zip");
        let mut writer = ZipWriter::new(File::create(&zip).unwrap());
        writer.start_file(format!("{TITLE}/saves/{SLOT}"), SimpleFileOptions::default()).unwrap();
        writer.write_all(b"story").unwrap();
        writer.finish().unwrap();
        import(&zip, &data).unwrap();
        assert_eq!(fs::read(data.join(TITLE).join("saves").join(SLOT)).unwrap(), b"story");
    }

    #[test]
    fn paths_leaving_the_saves_folder_are_refused() {
        assert!(inside_saves(Path::new("saves/../../evil")).is_err());
        assert_eq!(inside_saves(Path::new("beer-saves.txt")).unwrap(), None);
        assert_eq!(inside_saves(Path::new("x/saves/a/b")).unwrap(), Some(PathBuf::from("a/b")));
    }
}
