//! The texture tables file, `texpack.bin`: not shipped with Beer. The user
//! points the launcher at their copy once; it is checked (size and SHA-256)
//! and kept beside beer.exe, where beer.exe looks for it.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::Config;

pub const FILE: &str = "texpack.bin";
const SIZE: usize = 77_982;
const SHA256: &str = "1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// `ok`, `missing` or `wrong` (a file of that name that is not the tables).
    pub state: &'static str,
    pub path: PathBuf,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Is `bytes` the tables file?
pub fn verify(bytes: &[u8]) -> bool {
    bytes.len() == SIZE && hex(&Sha256::digest(bytes)) == SHA256
}

/// Where beer.exe looks for the file, in its order: beside beer.exe, then
/// the data folder.
fn places(config: &Config) -> Vec<PathBuf> {
    let mut places = Vec::new();
    if let Some(dir) = config.paths.beer_exe.parent().filter(|d| !d.as_os_str().is_empty()) {
        places.push(dir.join(FILE));
    }
    if !config.paths.data_dir.as_os_str().is_empty() {
        places.push(config.paths.data_dir.join(FILE));
    }
    places
}

pub fn status(config: &Config) -> Status {
    let mut wrong = None;
    for place in places(config) {
        match fs::read(&place) {
            Ok(bytes) if verify(&bytes) => return Status { state: "ok", path: place },
            Ok(_) => {
                wrong.get_or_insert(place);
            }
            Err(_) => {}
        }
    }
    match wrong {
        Some(path) => Status { state: "wrong", path },
        None => Status { state: "missing", path: places(config).into_iter().next().unwrap_or_default() },
    }
}

/// The verified file, for `BEER_TEXPACK`.
pub fn found(config: &Config) -> Option<PathBuf> {
    let status = status(config);
    (status.state == "ok").then_some(status.path)
}

/// Checks `source` and keeps a copy where beer.exe finds it.
pub fn import(config: &Config, source: &Path) -> Result<Status> {
    let bytes = fs::read(source).with_context(|| format!("Reading {}", source.display()))?;
    ensure!(
        verify(&bytes),
        "This is not the texture tables file: texpack.bin is {SIZE} bytes with a known checksum, and this file does not match."
    );
    let mut last = None;
    for place in places(config) {
        match crate::settings::atomic_write(&place, &bytes) {
            Ok(()) => return Ok(Status { state: "ok", path: place }),
            Err(error) => last = Some(error),
        }
    }
    match last {
        Some(error) => Err(error.context("Saving texpack.bin beside beer.exe or in the data folder")),
        None => bail!("Choose beer.exe first, so texpack.bin can be saved beside it"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_file_is_accepted_and_kept_beside_beer() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.beer_exe = temp.path().join("beer.exe");
        assert_eq!(status(&config).state, "missing");
        let wrong = temp.path().join("other.bin");
        fs::write(&wrong, vec![0u8; SIZE]).unwrap();
        assert!(import(&config, &wrong).is_err());
        fs::copy(&wrong, temp.path().join(FILE)).unwrap();
        assert_eq!(status(&config).state, "wrong");
        assert!(found(&config).is_none());
    }
}
