//! Which set each new cache entry belongs to, for the launcher's clean-up.
//!
//! The shader cache keeps every build's translations in one content-addressed
//! store, so an entry's name does not say which build made it. The inputs of
//! the shader cache start with the translator's identity (32 bytes), and two
//! translators of different identity can never ask for each other's entries.
//! With [`record_sets`] on for a cache folder, its entries are journaled by
//! that identity, their *set*:
//!
//! - `<root>/.sets/<set>.used`: written once a run, at the first lookup of the
//!   set, with the time in seconds since 1970. A run whose shaders are all
//!   cached writes no entry, so this is what shows the set is in use.
//! - `<root>/.sets/<set>.keys`: the key of each entry this set stored, 32
//!   bytes each, appended after the entry is published. A key only ever names
//!   an entry of its own set.
//!
//! The launcher removes only the listed entries of sets no run has used for a
//! while, and never the set used last, so the current build's entries are
//! never touched. Entries stored before the journal existed are in no list
//! and are kept. Journaling is best effort: an entry whose key was not
//! appended is simply never removed.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::CacheKey;

/// The journal's folder under a cache root.
pub const DIR: &str = ".sets";
/// Sets one process journals at most. A run has one translator identity; a
/// few spare cover tools that translate under more than one. Lookups of
/// further sets are not journaled (and so their entries are never removed).
const MAX_SETS: usize = 8;

static ROOT: OnceLock<(PathBuf, usize)> = OnceLock::new();

/// Journals the entries of the cache at `root` by the first `prefix` bytes
/// of their input. Call before the cache is opened; only the first call
/// counts.
pub fn record_sets(root: &Path, prefix: usize) {
    let _ = ROOT.set((root.to_owned(), prefix));
}

/// The journal of one cache folder.
#[derive(Debug)]
pub(crate) struct Journal {
    dir: PathBuf,
    prefix: usize,
    /// The sets this process has marked as used. Held for the process, at
    /// most [`MAX_SETS`].
    used: Mutex<Vec<Vec<u8>>>,
    /// Serializes appends, so the records of two threads never interleave.
    append: Mutex<()>,
}

impl Journal {
    /// The journal for a cache opened at `root`, when [`record_sets`] named it.
    pub(crate) fn for_root(root: &Path) -> Option<Self> {
        let (wanted, prefix) = ROOT.get()?;
        (wanted == root).then(|| Self::new(root, *prefix))
    }

    fn new(root: &Path, prefix: usize) -> Self {
        Self { dir: root.join(DIR), prefix, used: Mutex::default(), append: Mutex::default() }
    }

    fn set_of<'a>(&self, input: &'a [u8]) -> Option<&'a [u8]> {
        (self.prefix > 0 && input.len() >= self.prefix).then(|| &input[..self.prefix])
    }

    fn file(&self, set: &[u8], ext: &str) -> PathBuf {
        let hex: String = set.iter().map(|b| format!("{b:02x}")).collect();
        self.dir.join(format!("{hex}.{ext}"))
    }

    /// Marks the set of `input` as used by this run, once per run.
    pub(crate) fn looked_up(&self, input: &[u8]) {
        let Some(set) = self.set_of(input) else { return };
        {
            let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            if used.iter().any(|s| s == set) || used.len() >= MAX_SETS {
                return;
            }
            used.push(set.to_vec());
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let written = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(self.file(set, "used"), now.to_string()));
        if let Err(error) = written {
            tracing::debug!(%error, "shader cache: the set's last use was not written");
        }
    }

    /// Lists `key`, just published for `input`, under its set.
    pub(crate) fn stored(&self, input: &[u8], key: &CacheKey) {
        let Some(set) = self.set_of(input) else { return };
        if !self.used.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|s| s == set) {
            // A set past the cap: its entries stay unlisted, so they are kept.
            return;
        }
        let _append = self.append.lock().unwrap_or_else(|e| e.into_inner());
        let written = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file(set, "keys"))
            .and_then(|mut file| file.write_all(key.as_bytes()));
        if let Err(error) = written {
            tracing::debug!(%error, "shader cache: an entry was not listed under its set");
        }
    }

    #[cfg(test)]
    pub(crate) fn sets_held(&self) -> usize {
        self.used.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("beer-pipeline-sets-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_set_is_marked_once_and_lists_only_its_own_stored_keys() {
        let root = scratch("own");
        let journal = Journal::new(&root, 4);
        let a = [1, 1, 1, 1, 9, 9];
        let b = [2, 2, 2, 2, 9, 9];
        journal.looked_up(&a);
        journal.looked_up(&a);
        assert_eq!(journal.sets_held(), 1);
        let key = CacheKey::for_version("t", 1, &a);
        journal.stored(&a, &key);
        journal.stored(&a, &key);
        // `b` was never looked up in this process: not listed.
        journal.stored(&b, &CacheKey::for_version("t", 1, &b));
        let keys = std::fs::read(root.join(DIR).join("01010101.keys")).unwrap();
        assert_eq!(keys, [key.as_bytes().as_slice(), key.as_bytes()].concat());
        assert!(root.join(DIR).join("01010101.used").is_file());
        assert!(!root.join(DIR).join("02020202.keys").exists());
        // Inputs shorter than the set's identity are not journaled.
        journal.looked_up(&[1]);
        assert_eq!(journal.sets_held(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_sets_held_stop_at_the_cap() {
        let root = scratch("cap");
        let journal = Journal::new(&root, 1);
        for set in 0..=u8::MAX {
            journal.looked_up(&[set, 0]);
        }
        assert_eq!(journal.sets_held(), MAX_SETS);
        let _ = std::fs::remove_dir_all(root);
    }
}
