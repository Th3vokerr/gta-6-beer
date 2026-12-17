//! "Save logs": the launcher's and Beer's logs, a summary of the PC and the
//! game's settings, in one `.zip` the player saves where they choose and
//! shares with a problem report.
//!
//! Only the end of a long log is kept ([`TAIL`]), where the latest runs
//! are. Paths in the player's own Windows folder are written with `<user>`
//! in place of their user name, and the computer's name is left out, so the
//! archive can be posted in public.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::save_import::TITLE;

/// The most of one file kept: its last bytes.
const TAIL: u64 = 16 * 1024 * 1024;
/// The newest log files kept.
const MOST_LOGS: usize = 8;

/// Writes the archive to `dest` (`.zip` added if it has no extension) and
/// returns where it went.
pub fn save(base: &Path, data_dir: Option<&Path>, summary: &str, dest: &Path) -> Result<PathBuf> {
    let dest = if dest.extension().is_none() { dest.with_extension("zip") } else { dest.to_owned() };
    let part = dest.with_extension("zip.part");
    let written = write(base, data_dir, summary, &part);
    if let Err(error) = written {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    if dest.exists() {
        fs::remove_file(&dest).with_context(|| format!("Replacing {}", dest.display()))?;
    }
    fs::rename(&part, &dest).with_context(|| format!("Saving {}", dest.display()))?;
    Ok(dest)
}

fn write(base: &Path, data_dir: Option<&Path>, summary: &str, to: &Path) -> Result<()> {
    let file = File::create(to).with_context(|| format!("Creating {}", to.display()))?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let hide = Redact::from_environment();
    let mut add = |name: &str, text: &str| -> Result<()> {
        zip.start_file(name, options)?;
        zip.write_all(hide.text(text).as_bytes())?;
        Ok(())
    };
    add("summary.txt", summary)?;
    for path in newest_logs(&base.join("logs")) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        add(&format!("logs/{name}"), &tail_text(&path)?)?;
    }
    let config = base.join("launcher-config.json");
    if config.is_file() {
        add("launcher-config.json", &tail_text(&config)?)?;
    }
    if let Some(title) = data_dir.map(|d| d.join(TITLE)) {
        for name in ["settings.ini", "crashes.log"] {
            let path = title.join(name);
            if path.is_file() {
                add(&format!("game/{name}"), &tail_text(&path)?)?;
            }
        }
    }
    zip.finish()?.flush()?;
    Ok(())
}

/// The `.log` and `.txt` files of `dir`, newest first, at most [`MOST_LOGS`].
fn newest_logs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("log") || x.eq_ignore_ascii_case("txt"))
        })
        .map(|p| (fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(MOST_LOGS).map(|(_, p)| p).collect()
}

/// The file's text, only its last [`TAIL`] bytes if longer, UTF-16 or
/// UTF-8, without terminal colour codes.
fn tail_text(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("Reading {}", path.display()))?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(TAIL);
    let mut head = [0u8; 2];
    let utf16 = file.read(&mut head)? == 2 && (head == [0xFF, 0xFE] || head[1] == 0);
    file.seek(SeekFrom::Start(if utf16 { start & !1 } else { start }))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut bytes)?;
    let mut text = if utf16 {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_owned()
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    if start > 0 {
        let cut = text.find('\n').map_or(0, |i| i + 1);
        text = format!("[earlier lines left out: only the last {} MB are kept]\n{}", TAIL >> 20, &text[cut..]);
    }
    Ok(strip_colours(&text))
}

/// `text` without the terminal's colour codes (`ESC [ … m`).
fn strip_colours(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// What is left out of the shared text: the user name in paths and the
/// computer's name.
struct Redact {
    user: Option<String>,
    computer: Option<String>,
}

impl Redact {
    fn from_environment() -> Self {
        let user = std::env::var_os("USERPROFILE")
            .and_then(|p| PathBuf::from(p).file_name().map(|n| n.to_string_lossy().into_owned()))
            .or_else(|| std::env::var("USERNAME").ok());
        Self {
            user: user.filter(|u| !u.is_empty()),
            computer: std::env::var("COMPUTERNAME").ok().filter(|c| c.len() >= 3),
        }
    }

    fn text(&self, text: &str) -> String {
        let mut text = text.to_owned();
        if let Some(user) = &self.user {
            for sep in ["\\\\", "\\", "/"] {
                text = replace_ignoring_case(&text, &format!("users{sep}{user}"), &format!("Users{sep}<user>"));
            }
        }
        if let Some(computer) = &self.computer {
            text = replace_ignoring_case(&text, computer, "<pc>");
        }
        text
    }
}

/// `text` with every `from` (ASCII letters of any case) as `to`.
fn replace_ignoring_case(text: &str, from: &str, to: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = from.to_ascii_lowercase();
    if needle.is_empty() || !lower.contains(&needle) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + found]);
        out.push_str(to);
        at += found + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_and_computer_names_are_left_out() {
        let hide = Redact { user: Some("Sam".into()), computer: Some("DESKTOP-42".into()) };
        let text = r#"E:\Users\sam\AppData x "E:\\Users\\SAM\\Desktop" e:/users/Sam/a DESKTOP-42 Samples"#;
        assert_eq!(
            hide.text(text),
            r#"E:\Users\<user>\AppData x "E:\\Users\\<user>\\Desktop" e:/Users/<user>/a <pc> Samples"#
        );
    }

    #[test]
    fn colours_are_stripped() {
        assert_eq!(strip_colours("\u{1b}[2mtime\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m x"), "time  INFO x");
    }

    #[test]
    fn the_archive_holds_the_logs_summary_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("beer");
        let data = dir.path().join("data");
        fs::create_dir_all(base.join("logs")).unwrap();
        fs::create_dir_all(data.join(TITLE)).unwrap();
        fs::write(base.join("logs").join("launcher.log"), "\u{1b}[32mline\u{1b}[0m\n").unwrap();
        fs::write(base.join("logs").join("dump.dmp"), "binary").unwrap();
        fs::write(data.join(TITLE).join("settings.ini"), "[picture]\n").unwrap();
        let saved = save(&base, Some(&data), "summary", &dir.path().join("out")).unwrap();
        assert_eq!(saved.extension().unwrap(), "zip");
        let mut zip = zip::ZipArchive::new(File::open(&saved).unwrap()).unwrap();
        let mut names: Vec<String> = zip.file_names().map(str::to_owned).collect();
        names.sort();
        assert_eq!(names, ["game/settings.ini", "logs/launcher.log", "summary.txt"]);
        let mut log = String::new();
        zip.by_name("logs/launcher.log").unwrap().read_to_string(&mut log).unwrap();
        assert_eq!(log, "line\n");
        assert!(!dir.path().join("out.zip.part").exists());
    }
}
