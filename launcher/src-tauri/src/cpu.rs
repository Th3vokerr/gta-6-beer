//! Checks the runner's CPU baseline before starting it, including PC Setup's
//! automatic profile query. Release builds of beer.exe target x86-64-v3 and
//! carry the `BEER-CPU:x86-64-v3;` marker; a custom build without it is not
//! judged.
use std::io::{self, Read};
use std::path::Path;

const V3_MARKER: &[u8] = b"BEER-CPU:x86-64-v3;";

#[cfg(target_arch = "x86_64")]
fn unavailable() -> Vec<&'static str> {
    // The features `-C target-cpu=x86-64-v3` adds over the x64 baseline. Rust's
    // detection includes the operating system's support for the AVX state.
    macro_rules! detect {
        ($($feature:tt),+) => {
            [$(($feature, std::is_x86_feature_detected!($feature))),+]
        };
    }
    detect!(
        "avx2",
        "avx",
        "bmi1",
        "bmi2",
        "f16c",
        "fma",
        "lzcnt",
        "movbe",
        "xsave",
        "sse3",
        "ssse3",
        "sse4.1",
        "sse4.2",
        "popcnt",
        "cmpxchg16b"
    )
    .into_iter()
    .filter_map(|(name, present)| (!present).then_some(name))
    .collect()
}

#[cfg(not(target_arch = "x86_64"))]
fn unavailable() -> Vec<&'static str> {
    // A translated x64 process may report different capabilities.
    Vec::new()
}

fn marked_v3(mut reader: impl Read) -> io::Result<bool> {
    // Keep the tail of every read so a marker split across two reads is found.
    let mut buf = vec![0; 64 * 1024];
    let mut carry = 0;
    loop {
        let n = reader.read(&mut buf[carry..])?;
        if n == 0 {
            return Ok(false);
        }
        let end = carry + n;
        if buf[..end]
            .windows(V3_MARKER.len())
            .any(|bytes| bytes == V3_MARKER)
        {
            return Ok(true);
        }
        carry = end.min(V3_MARKER.len() - 1);
        buf.copy_within(end - carry..end, 0);
    }
}

fn check(missing: &[&str], inspect: impl FnOnce() -> io::Result<bool>) -> Option<String> {
    // A supported CPU never reads the file. A missing or unreadable runner
    // shows its own path error later, not a guessed CPU problem.
    if missing.is_empty() || !inspect().unwrap_or(false) {
        return None;
    }
    Some(format!(
        "This build needs an x86-64-v3 CPU. Unavailable features: {}.",
        missing.join(", ").to_ascii_uppercase()
    ))
}

/// Why `exe` cannot run on this CPU, or `None` when it can (or is not marked).
pub fn incompatibility(exe: &Path) -> Option<String> {
    check(&unavailable(), || marked_v3(std::fs::File::open(exe)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_cpu_only_blocks_marked_v3_runners() {
        assert_eq!(
            check(&["avx2", "bmi1"], || marked_v3(V3_MARKER)).as_deref(),
            Some("This build needs an x86-64-v3 CPU. Unavailable features: AVX2, BMI1.")
        );
        assert!(check(&["bmi2"], || marked_v3(&b"BEER-CPU:x86-64-v2;"[..])).is_none());
        assert!(check(&["avx2"], || Err(io::ErrorKind::PermissionDenied.into())).is_none());
        assert!(check(&[], || panic!("checked a supported CPU")).is_none());
    }

    #[test]
    fn finds_markers_crossing_a_read_boundary() {
        let mut bytes = vec![0; 64 * 1024 - 4];
        bytes.extend_from_slice(V3_MARKER);
        assert!(marked_v3(bytes.as_slice()).unwrap());
        bytes.pop();
        assert!(!marked_v3(bytes.as_slice()).unwrap());
    }

    #[test]
    fn the_core_source_carries_the_marker() {
        let main = include_str!("../../../apps/beer/src/main.rs");
        assert!(main.contains(std::str::from_utf8(V3_MARKER).unwrap()));
    }
}
