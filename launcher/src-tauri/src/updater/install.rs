//! Validate the whole package before moving any installed file. Every new
//! file is staged beside its destination first; only then are the originals
//! moved to backups and the new files moved in. Any failure, a failed
//! relaunch included, puts every original back. A separate running launcher
//! keeps its `.old` backup until the new launcher has started.
use super::*;

pub(super) struct Package {
    entries: Vec<(PathBuf, Vec<u8>)>,
    launcher: Option<Vec<u8>>,
    /// Shader file names (lower case) other Beer versions shipped: removed
    /// too when this package does not have them (a version switch).
    released: std::collections::HashSet<String>,
}

impl Package {
    #[cfg(test)]
    pub(super) fn launcher(&self) -> Option<&[u8]> {
        self.launcher.as_deref()
    }

    pub(super) fn launcher_bytes(&self) -> Option<&[u8]> {
        self.launcher.as_deref()
    }

    /// The package's shader file names, lower case.
    pub(super) fn shader_names(&self) -> impl Iterator<Item = String> + '_ {
        self.entries
            .iter()
            .filter(|(path, _)| path.parent() == Some(Path::new("shader-replace")))
            .filter_map(|(path, _)| path.file_name()?.to_str().map(str::to_ascii_lowercase))
    }

    /// Also removes, when installed, these shader files other versions shipped.
    pub(super) fn retire_also(&mut self, names: std::collections::HashSet<String>) {
        self.released = names;
    }

    #[cfg(test)]
    pub(super) fn entry_names(&self) -> Vec<String> {
        self.entries.iter().map(|(path, _)| path.to_string_lossy().replace('\\', "/")).collect()
    }
}

pub(super) fn unpack(archive_file: File) -> Result<Package> {
    let mut archive = ZipArchive::new(archive_file).context("Opening downloaded ZIP archive")?;
    let mut entries: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut launcher_bytes: Option<Vec<u8>> = None;
    let mut core = false;

    // Windows paths are case-insensitive: two entries for one file are refused.
    let mut paths = std::collections::HashSet::new();
    // All members together stay within the archive limit.
    let mut remaining = MAX_RELEASE_ZIP;
    for i in 0..archive.len() {
        let mut member = archive.by_index(i).context("Reading ZIP entry")?;
        if member.is_dir() {
            continue;
        }
        let Some(rel) = allowed_release_entry(member.name()) else {
            continue;
        };
        ensure!(
            paths.insert(rel.to_string_lossy().to_ascii_lowercase()),
            "Duplicate release entry {}",
            rel.display()
        );
        let limit = MAX_RELEASE_MEMBER.min(remaining);
        ensure!(member.size() <= limit, "Archive member {} exceeds size limit", rel.display());
        let mut bytes = Vec::with_capacity(member.size() as usize);
        member
            .by_ref()
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("Extracting {}", rel.display()))?;
        // The size the archive states, exactly: a member that ends early or
        // runs past it is damaged.
        ensure!(
            bytes.len() as u64 == member.size(),
            "Archive member {} does not match its stated size",
            rel.display()
        );
        remaining -= bytes.len() as u64;
        if rel == Path::new(CORE) || rel == Path::new(LAUNCHER) {
            ensure!(!bytes.is_empty(), "Empty executable in update: {}", rel.display());
        }
        if rel == Path::new(LAUNCHER) {
            launcher_bytes = Some(bytes);
        } else {
            core |= rel == Path::new(CORE);
            entries.push((rel, bytes));
        }
    }

    ensure!(core, "Downloaded release archive is missing the core executable");
    ensure!(launcher_bytes.is_some(), "Downloaded Beer release is missing beer-launcher.exe");
    // Replace beer.exe first: when a running game holds it, the update stops
    // before anything else has moved.
    entries.sort_by_key(|(rel, _)| rel != Path::new(CORE));
    Ok(Package { entries, launcher: launcher_bytes, released: Default::default() })
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: a junction or a link.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(!linked(&meta), "Refusing to replace a linked path: {}", path.display());
            Ok(Some(meta))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

struct Change<'a> {
    dest: PathBuf,
    original: Option<PathBuf>,
    /// The bytes this update put at `dest`; `None` until they are in place.
    published: Option<&'a [u8]>,
}

impl Change<'_> {
    fn undo(&self) -> Result<()> {
        let restore = || -> Result<()> {
            if let Some(original) = &self.original {
                move_to_vacant(original, &self.dest)?;
            }
            Ok(())
        };
        let Some(expected) = self.published else {
            return restore();
        };
        let Some(meta) = metadata(&self.dest)? else {
            return restore();
        };
        ensure!(meta.is_file(), "Installed file was replaced with a folder");

        // Move it aside first, so a file another process puts there after the
        // comparison is never overwritten or removed. Only the bytes this
        // update installed are discarded.
        let parent = self.dest.parent().context("Missing update folder")?;
        let holding = tempfile::Builder::new().prefix(".beer-undo-").tempdir_in(parent)?;
        let path = holding.path().join("installed");
        move_to_vacant(&self.dest, &path)?;
        let result = (|| -> Result<()> {
            ensure!(
                metadata(&path)?.is_some_and(|m| m.is_file() && m.len() == expected.len() as u64),
                "Installed file changed during update"
            );
            let mut file = File::open(&path)?;
            let mut buf = [0; 16384];
            for part in expected.chunks(buf.len()) {
                file.read_exact(&mut buf[..part.len()])?;
                ensure!(&buf[..part.len()] == part, "Installed file changed during update");
            }
            ensure!(file.read(&mut buf)? == 0, "Installed file grew during update");
            restore()
        })();
        if let Err(error) = result {
            if let Err(back) = move_to_vacant(&path, &self.dest) {
                let _ = holding.keep();
                bail!("{error:#}. Could not put back {} ({back:#})", path.display());
            }
            return Err(error);
        }
        Ok(())
    }
}

/// Moves `from` to `to`, which must not exist: a file another process has put
/// at `to` meanwhile is never overwritten.
#[cfg(windows)]
fn move_to_vacant(from: &Path, to: &Path) -> Result<()> {
    use windows::{Win32::Storage::FileSystem::MoveFileW, core::HSTRING};
    // SAFETY: both strings are owned and NUL-terminated for the whole call.
    unsafe { MoveFileW(&HSTRING::from(from.as_os_str()), &HSTRING::from(to.as_os_str())) }?;
    Ok(())
}

#[cfg(not(windows))]
fn move_to_vacant(from: &Path, to: &Path) -> Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)?;
    Ok(())
}

struct Journal<'a> {
    backups: tempfile::TempDir,
    changed: Vec<Change<'a>>,
    created: Vec<PathBuf>,
}

pub(super) fn stage(dest: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(dest.parent().context("Missing update folder")?)
        .with_context(|| format!("Staging {}", dest.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.as_file().sync_all())
        .with_context(|| format!("Writing {}", dest.display()))?;
    Ok(file)
}

/// A launcher backup that could not be put back must survive the next
/// launcher's `.old` cleanup. Keeps it on its own drive, even for a
/// portable launcher in another folder.
fn retain_launcher(original: &Path, backups: &Path) -> Result<PathBuf> {
    let parent = original.parent().context("Missing launcher folder")?;
    let separate = if Some(parent) == backups.parent() {
        None
    } else {
        Some(tempfile::Builder::new().prefix(".beer-restore-").tempdir_in(parent)?)
    };
    let folder = separate.as_ref().map_or(backups, |dir| dir.path());
    let recovery = folder.join("launcher.old");
    if move_to_vacant(original, &recovery).is_err() {
        // A scanner can hold the .old file open without sharing deletes.
        // Keep a complete copy outside the launcher's cleanup instead.
        let mut copy = NamedTempFile::new_in(folder)?;
        std::io::copy(&mut File::open(original)?, &mut copy)?;
        copy.as_file().sync_all()?;
        copy.persist_noclobber(&recovery)?;
    }
    if let Some(dir) = separate {
        let _ = dir.keep();
    }
    Ok(recovery)
}

impl<'a> Journal<'a> {
    fn ensure_parent(&mut self, root: &Path, rel: &Path) -> Result<()> {
        let mut dir = root.to_owned();
        for part in rel.parent().context("Missing update path")?.components() {
            dir.push(part);
            if let Some(meta) = metadata(&dir)? {
                ensure!(meta.is_dir(), "Not a folder: {}", dir.display());
            } else {
                fs::create_dir(&dir)?;
                self.created.push(dir.clone());
            }
        }
        Ok(())
    }

    fn save(&mut self, dest: &Path, running: bool) -> Result<Option<PathBuf>> {
        let Some(meta) = metadata(dest)? else {
            ensure!(!running, "The running launcher has been moved");
            return Ok(None);
        };
        ensure!(meta.is_file(), "Not a regular file: {}", dest.display());
        // Windows can rename the running launcher on its own drive. The new
        // launcher deletes this one backup once the old one has exited.
        let backup = if running {
            let path = append_suffix(dest, ".old");
            ensure!(
                metadata(&path)?.is_none(),
                "A launcher backup already exists at {}. Close all Beer windows, wait for the old launcher to exit, then reopen Beer and retry.",
                path.display()
            );
            path
        } else {
            self.backups.path().join(self.changed.len().to_string())
        };
        move_to_vacant(dest, &backup).with_context(|| format!("Backing up {}", dest.display()))?;
        Ok(Some(backup))
    }

    fn replace(&mut self, dest: &Path, staging: NamedTempFile, bytes: &'a [u8], running: bool) -> Result<()> {
        let original = self.save(dest, running)?;
        let installed = staging.persist_noclobber(dest);
        self.changed.push(Change {
            dest: dest.to_owned(),
            original,
            published: installed.is_ok().then_some(bytes),
        });
        installed.map_err(|e| anyhow!("Installing {}: {}", dest.display(), e.error))?;
        Ok(())
    }

    fn retire(&mut self, dest: &Path) -> Result<()> {
        if let Some(original) = self.save(dest, false)? {
            self.changed.push(Change { dest: dest.to_owned(), original: Some(original), published: None });
        }
        Ok(())
    }

    fn restore(self, cause: anyhow::Error) -> anyhow::Error {
        let mut failures = Vec::new();
        for change in self.changed.into_iter().rev() {
            if let Err(error) = change.undo() {
                let dest = &change.dest;
                let original = match &change.original {
                    Some(path) if *path == append_suffix(dest, ".old") => {
                        match retain_launcher(path, self.backups.path()) {
                            Ok(retained) => retained.display().to_string(),
                            Err(err) => format!(
                                "Could not protect {} from startup cleanup ({err:#}). Copy it before reopening {}",
                                path.display(),
                                dest.display()
                            ),
                        }
                    }
                    Some(path) => path.display().to_string(),
                    None => "new file".to_owned(),
                };
                failures.push(format!("{original} -> {}: {error:#}", dest.display()));
            }
        }
        for dir in self.created.into_iter().rev() {
            // Only an empty folder this update made: never user content.
            let _ = fs::remove_dir(dir);
        }
        if failures.is_empty() {
            return cause;
        }
        anyhow!(
            "{cause:#}. Could not restore all files: {}. Backups kept in {}",
            failures.join(", "),
            self.backups.keep().display()
        )
    }

    /// Removes shaders an earlier release shipped that this one no longer
    /// has. A shader-replace file Beer never shipped is the user's own and
    /// stays, whatever its name.
    fn retire_shaders(&mut self, root: &Path, package: &Package) -> Result<()> {
        let existing = root.join("shader-replace");
        let incoming: std::collections::HashSet<_> = package
            .entries
            .iter()
            .filter(|(path, _)| path.parent() == Some(Path::new("shader-replace")))
            .filter_map(|(path, _)| path.file_name()?.to_str().map(str::to_ascii_lowercase))
            .collect();
        if incoming.is_empty() || metadata(&existing)?.is_none() {
            return Ok(());
        }
        let mut obsolete = Vec::new();
        for file in fs::read_dir(&existing)? {
            let file = file?;
            let name = file.file_name().to_string_lossy().to_ascii_lowercase();
            if !incoming.contains(&name)
                && crate::pcsetup::release_shader_name(&name)
                && (crate::pcsetup::SHIPPED_SHADERS.binary_search(&name.as_str()).is_ok()
                    || package.released.contains(&name))
            {
                obsolete.push(file.path());
            }
        }
        for path in obsolete {
            self.retire(&path)?;
        }
        Ok(())
    }
}

/// Installs `package` into `root`. `current` is the running launcher; with
/// a launcher in the package, the new launcher is put both at `current` and
/// at `root\beer-launcher.exe` (a portable launcher in another folder), and
/// `launch` starts it. Any error, `launch`'s included, restores every file.
pub(super) fn apply(
    package: Package,
    root: &Path,
    current: Option<&Path>,
    launch: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let mut journal = Journal {
        backups: tempfile::Builder::new().prefix(".beer-restore-").tempdir_in(root)?,
        changed: Vec::new(),
        created: Vec::new(),
    };
    let result = (|| -> Result<()> {
        // Finish every write that can fail (a launcher on another drive
        // included) before moving any original. Only the moves need undoing.
        let mut staged = Vec::with_capacity(package.entries.len());
        for (rel, bytes) in &package.entries {
            journal.ensure_parent(root, rel)?;
            let dest = root.join(rel);
            staged.push((stage(&dest, bytes)?, dest, bytes));
        }
        let canonical = root.join(LAUNCHER);
        let mut launchers = Vec::new();
        let mut target = current;
        if let (Some(current), Some(bytes)) = (current, &package.launcher) {
            if canonical != current && fs::canonicalize(&canonical).ok() != Some(fs::canonicalize(current)?) {
                launchers.push((stage(&canonical, bytes)?, canonical.as_path(), bytes, false));
            }
            launchers.push((stage(current, bytes)?, current, bytes, true));
            // `launch` is given the launcher beside the runner; a portable
            // copy elsewhere is updated too, and the caller may start it.
            target = Some(&canonical);
        }

        for (file, dest, bytes) in staged {
            journal.replace(&dest, file, bytes, false)?;
        }
        journal.retire_shaders(root, &package)?;
        for (file, dest, bytes, running) in launchers {
            journal.replace(dest, file, bytes, running)?;
        }
        if let Some(target) = target {
            launch(target)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        return Err(journal.restore(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped_shader() -> String {
        format!("shader-replace/{}", crate::pcsetup::SHIPPED_SHADERS[0])
    }

    fn package() -> Package {
        Package {
            entries: vec![
                ("beer.exe".into(), b"new core".to_vec()),
                ("licenses/D3D12MA-LICENSE.txt".into(), b"new license".to_vec()),
                ("shader-replace/0123456789abcdef.pixel.dxil".into(), b"new shader".to_vec()),
            ],
            launcher: Some(b"new launcher".to_vec()),
            released: Default::default(),
        }
    }

    /// Opens `path` so that it cannot be renamed or deleted while held.
    #[cfg(windows)]
    fn deny_rename(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ only.
        File::options().read(true).share_mode(1).open(path).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_file_stops_the_update_before_anything_moves_and_a_retry_works() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let current = root.join("portable.exe");
        let canonical = root.join(LAUNCHER);
        let core = root.join(CORE);
        let licenses = root.join("licenses");
        fs::write(&current, b"portable").unwrap();
        fs::write(&canonical, b"installed").unwrap();
        fs::write(&core, b"original").unwrap();
        let locked = deny_rename(&core);
        let attempt = || apply(package(), root, Some(&current), |_| panic!("started a launcher after a failure"));

        // A late staging error is reported before the core is even moved.
        fs::write(&licenses, b"in the way").unwrap();
        let error = attempt().unwrap_err();
        assert!(error.to_string().contains("Not a folder"), "{error:#}");
        assert_eq!(fs::read(&licenses).unwrap(), b"in the way");
        fs::remove_file(&licenses).unwrap();
        // The game holding beer.exe.
        assert!(attempt().unwrap_err().to_string().contains(CORE));
        assert_eq!(fs::read(&core).unwrap(), b"original");
        drop(locked);

        // A locked launcher, after the core was replaced: all of it goes back.
        let locked = deny_rename(&canonical);
        for _ in 0..2 {
            let error = attempt().unwrap_err();
            assert!(error.to_string().contains(LAUNCHER), "{error:#}");
            assert_eq!(fs::read(&core).unwrap(), b"original");
            assert_eq!(fs::read(&canonical).unwrap(), b"installed");
            assert_eq!(fs::read(&current).unwrap(), b"portable");
            assert_eq!(fs::read_dir(root).unwrap().count(), 3);
        }
        drop(locked);
        apply(package(), root, Some(&current), |target| {
            assert_eq!(target, canonical);
            assert_eq!(fs::read(target)?, b"new launcher");
            assert_eq!(fs::read(&current)?, b"new launcher");
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(core).unwrap(), b"new core");
    }

    #[test]
    fn a_staged_file_gone_after_the_backup_restores_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join(CORE);
        fs::write(&dest, b"original").unwrap();
        let mut journal = Journal {
            backups: tempfile::tempdir_in(dir.path()).unwrap(),
            changed: Vec::new(),
            created: Vec::new(),
        };
        let staged = stage(&dest, b"new").unwrap();
        fs::rename(staged.path(), dir.path().join("moved")).unwrap();
        let error = journal.replace(&dest, staged, b"new", false).unwrap_err();
        assert!(!dest.exists());
        assert!(journal.restore(error).to_string().contains("Installing"));
        assert_eq!(fs::read(dest).unwrap(), b"original");
    }

    #[test]
    fn restoring_keeps_a_file_made_again_meanwhile_and_the_original() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("shader.dxil");
        fs::write(&dest, b"original").unwrap();
        let mut journal = Journal {
            backups: tempfile::tempdir_in(root.path()).unwrap(),
            changed: Vec::new(),
            created: Vec::new(),
        };
        let backup = journal.backups.path().join("0");
        journal.retire(&dest).unwrap();
        fs::write(&dest, b"another process").unwrap();
        let error = journal.restore(anyhow!("failed update")).to_string();
        assert_eq!(fs::read(dest).unwrap(), b"another process");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        assert!(error.contains(&backup.display().to_string()));
    }

    #[test]
    fn a_failed_relaunch_keeps_files_another_process_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let current = root.join(LAUNCHER);
        let license = root.join("licenses/D3D12MA-LICENSE.txt");
        let shader = root.join("shader-replace/0123456789abcdef.pixel.dxil");
        fs::write(&current, b"original launcher").unwrap();
        fs::create_dir_all(license.parent().unwrap()).unwrap();
        fs::write(&license, b"original license").unwrap();
        let error = apply(package(), root, Some(&current), |_| {
            fs::remove_file(&license)?;
            fs::write(&license, b"another license")?;
            fs::write(&shader, b"another shader")?;
            bail!("launch failed")
        })
        .unwrap_err();
        assert_eq!(fs::read(&license).unwrap(), b"another license");
        assert_eq!(fs::read(&shader).unwrap(), b"another shader");
        assert_eq!(fs::read(&current).unwrap(), b"original launcher");
        let recovery = fs::read_dir(root)
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with(".beer-restore-"))
            .unwrap();
        assert!(error.to_string().contains(&recovery.path().display().to_string()));
        assert!(
            fs::read_dir(recovery.path())
                .unwrap()
                .flatten()
                .any(|entry| fs::read(entry.path()).unwrap() == b"original license")
        );
    }

    #[test]
    fn restoring_accepts_a_new_file_that_is_already_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let current = root.join(LAUNCHER);
        fs::write(&current, b"old").unwrap();
        let error = apply(package(), root, Some(&current), |_| {
            fs::remove_file(root.join(CORE))?;
            bail!("launch failed")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "launch failed");
        assert_eq!(fs::read(current).unwrap(), b"old");
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_blocked_restore_keeps_the_originals_even_after_launcher_cleanup() {
        for separate in [false, true] {
            check_blocked_restore(separate, false);
            check_blocked_restore(separate, true);
        }
    }

    #[cfg(windows)]
    fn check_blocked_restore(separate: bool, lock_original: bool) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let core = root.join(CORE);
        let portable = tempfile::tempdir().unwrap();
        let launcher_dir = if separate { portable.path() } else { root };
        let current = launcher_dir.join(LAUNCHER);
        let previous = b"MZ...BEER-BUILD-ID:123456789abc-20261212000000;launcher-config.json";
        fs::write(&current, previous).unwrap();
        fs::write(&core, b"original").unwrap();
        let mut locks = None;
        let error = apply(package(), root, Some(&current), |_| {
            let locked = if lock_original { append_suffix(&current, ".old") } else { current.clone() };
            locks = Some((deny_rename(&core), deny_rename(&locked)));
            bail!("launch failed")
        })
        .unwrap_err()
        .to_string();
        drop(locks);
        cleanup_backup(&append_suffix(&current, ".old"));
        assert!(error.contains("launch failed") && error.contains("Could not restore"), "{error}");
        assert!(!root.join("licenses").exists());
        assert!(!root.join("shader-replace").exists());
        let mut originals = Vec::new();
        for entry in fs::read_dir(root).unwrap().chain(fs::read_dir(portable.path()).unwrap()).flatten() {
            if entry.path().is_dir() {
                for backup in fs::read_dir(entry.path()).unwrap().flatten() {
                    assert!(error.contains(&backup.path().display().to_string()), "{error}");
                    originals.push(fs::read(backup.path()).unwrap());
                }
            }
        }
        assert!(originals.contains(&b"original".to_vec()));
        assert!(originals.contains(&previous.to_vec()));
    }

    #[test]
    fn a_failed_self_replace_or_start_restores_files_and_removed_shaders() {
        let retired = shipped_shader();
        for blocked in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let current = root.join("renamed.exe");
            let old = append_suffix(&current, ".old");
            let original = [
                CORE,
                "renamed.exe",
                LAUNCHER,
                retired.as_str(),
                "mods/sample.dll",
                "cache/file",
                "data/settings.ini",
            ];
            for name in original {
                let path = root.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, name).unwrap();
            }
            if blocked {
                fs::write(&old, b"previous").unwrap();
            }
            let mut called = false;
            let error = apply(package(), root, Some(&current), |target| {
                called = true;
                assert_eq!(fs::read(target).unwrap(), b"new launcher");
                assert_eq!(fs::read(&current).unwrap(), b"new launcher");
                bail!("synthetic launch failure")
            });
            assert!(error.is_err());
            assert_eq!(called, !blocked);
            assert_eq!(old.exists(), blocked);
            if blocked {
                assert_eq!(fs::read(&old).unwrap(), b"previous");
                assert!(error.unwrap_err().to_string().contains("reopen Beer"));
            }
            for name in original {
                assert_eq!(fs::read(root.join(name)).unwrap(), name.as_bytes(), "{name}");
            }
            assert!(!root.join("licenses").exists());
            assert!(!root.join("shader-replace/0123456789abcdef.pixel.dxil").exists());
        }
    }

    #[test]
    fn a_portable_launcher_in_another_folder_is_updated_with_the_install() {
        let install = tempfile::tempdir().unwrap();
        let portable = tempfile::tempdir().unwrap();
        let root = install.path();
        let current = portable.path().join("my-launcher.exe");
        fs::write(&current, b"portable launcher").unwrap();
        fs::write(root.join(CORE), b"old core").unwrap();
        apply(package(), root, Some(&current), |target| {
            assert_eq!(target, root.join(LAUNCHER));
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(root.join(LAUNCHER)).unwrap(), b"new launcher");
        assert_eq!(fs::read(&current).unwrap(), b"new launcher");
        assert_eq!(fs::read(root.join(CORE)).unwrap(), b"new core");
        // The portable launcher's backup waits beside it for the next start.
        assert_eq!(fs::read(append_suffix(&current, ".old")).unwrap(), b"portable launcher");

        // And a failed start there puts both launchers back.
        fs::remove_file(append_suffix(&current, ".old")).unwrap();
        fs::write(&current, b"portable launcher").unwrap();
        fs::write(root.join(LAUNCHER), b"installed launcher").unwrap();
        let before = fs::read(root.join(CORE)).unwrap();
        apply(package(), root, Some(&current), |_| bail!("could not start")).unwrap_err();
        assert_eq!(fs::read(&current).unwrap(), b"portable launcher");
        assert_eq!(fs::read(root.join(LAUNCHER)).unwrap(), b"installed launcher");
        assert_eq!(fs::read(root.join(CORE)).unwrap(), before);
        assert!(!append_suffix(&current, ".old").exists());
    }

    #[test]
    fn a_successful_install_keeps_the_users_shaders_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let current = root.join(LAUNCHER);
        fs::write(&current, b"old launcher").unwrap();
        let retired = shipped_shader();
        fs::create_dir_all(root.join("shader-replace")).unwrap();
        fs::write(root.join(&retired), b"shipped before").unwrap();
        let custom = [
            "shader-replace/1111222233334444.pixel.dxil",
            "data/settings.ini",
            "mods/sample.dll",
            "cache/test",
            "launcher-config.json",
            "saves/slot",
        ];
        for name in custom {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name).unwrap();
        }
        apply(package(), root, Some(&current), |path| {
            assert_eq!(path, current);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new launcher");
        assert_eq!(fs::read(append_suffix(&current, ".old")).unwrap(), b"old launcher");
        // Shipped by an earlier release and not by this one: removed.
        assert!(!root.join(&retired).exists());
        for name in custom {
            assert_eq!(fs::read(root.join(name)).unwrap(), name.as_bytes(), "{name}");
        }
    }
}
