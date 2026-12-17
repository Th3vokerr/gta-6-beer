//! A second texpack decoder, vendored in `beer-texfast` (about twice as fast
//! as [`super::texpack`] on AVX2 CPUs), chosen with `BEER_TEXPACK_FAST`:
//!
//! - unset, `0` or `off`: not used (the default until real streams have been
//!   checked);
//! - `verify`: every stream is decoded by both, the bytes compared, and the
//!   result of [`super::texpack`] kept, so a run counts differences without
//!   changing what is shown or stored;
//! - `1` or `on`: this decoder, with [`super::texpack`] taking over a stream
//!   it refuses.
//!
//! It reads the same table file as [`super::texpack`] ([`install`] is given
//! the bytes [`super::texpack::install`] accepted). The store of decoded
//! results is keyed by [`super::texpack::IDENTITY`] and stays as it is: this
//! decoder is used only once a `verify` run shows the same bytes, and the
//! BC7 A/B reading (`BEER_TEXPACK_OLD_BC7=1`) turns it off.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use super::texpack::Error;

/// What `BEER_TEXPACK_FAST` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Verify,
    On,
}

/// `BEER_TEXPACK_FAST`'s value, read once.
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        mode_of(std::env::var("BEER_TEXPACK_FAST").ok().as_deref(), super::texpack::old_bc7_reading())
    })
}

/// [`mode`] for a value of the switch; the old BC7 reading turns it off
/// (this decoder reads BC7 the fixed way only).
pub fn mode_of(value: Option<&str>, old_bc7: bool) -> Mode {
    if old_bc7 {
        return Mode::Off;
    }
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("verify" | "check") => Mode::Verify,
        Some("1" | "on" | "true" | "yes") => Mode::On,
        _ => Mode::Off,
    }
}

/// This decoder's tables.
pub struct Tables(beer_texfast::Tables);

impl Tables {
    pub fn parse(bytes: &[u8]) -> Result<Tables, Error> {
        beer_texfast::Tables::parse(bytes).map(Tables).map_err(|_| Error("the fast decoder cannot read the table file"))
    }
}

static INSTALLED: OnceLock<Option<Tables>> = OnceLock::new();

/// Takes the table file [`super::texpack::install`] accepted. Does nothing
/// when [`mode`] is off; a file this decoder cannot read leaves it unused.
pub fn install(bytes: &[u8]) {
    if mode() != Mode::Off {
        let _ = INSTALLED.set(Tables::parse(bytes).ok());
    }
}

/// How one [`decode_or`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// This decoder was not asked (off, or no tables).
    Unused,
    /// On: this decoder wrote the result.
    Fast,
    /// On: this decoder refused the stream; the other one wrote the result.
    FellBack,
    /// Verify: both wrote the same bytes, or both refused.
    Same,
    /// Verify: both decoded, the bytes differ.
    Differ,
    /// Verify: only this decoder refused the stream.
    FastRefused,
    /// Verify: only the other decoder refused the stream.
    SlowRefused,
}

/// Unpacks `src` into `dst` as [`mode`] says, with `slow` the
/// [`super::texpack`] decode.
pub fn decode_or(
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    slow: impl FnOnce(&mut [u8]) -> Result<(), Error>,
) -> (Result<(), Error>, Verdict) {
    match INSTALLED.get() {
        Some(Some(tables)) => decode_with(mode(), tables, bc, src, dst, slow),
        _ => (slow(dst), Verdict::Unused),
    }
}

/// [`decode_or`] for a given mode and tables.
pub fn decode_with(
    mode: Mode,
    tables: &Tables,
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    slow: impl FnOnce(&mut [u8]) -> Result<(), Error>,
) -> (Result<(), Error>, Verdict) {
    match mode {
        Mode::Off => (slow(dst), Verdict::Unused),
        // `dst` is left untouched when the fast decode fails.
        Mode::On => match beer_texfast::decode(bc, src, dst, &tables.0) {
            Ok(()) => (Ok(()), Verdict::Fast),
            Err(_) => (slow(dst), Verdict::FellBack),
        },
        Mode::Verify => {
            let start = Instant::now();
            let kept = slow(dst);
            let slow_ns = start.elapsed().as_nanos() as u64;
            let mut fast = vec![0u8; dst.len()];
            let start = Instant::now();
            let other = beer_texfast::decode(bc, src, &mut fast, &tables.0);
            let fast_ns = start.elapsed().as_nanos() as u64;
            let verdict = match (&kept, &other) {
                (Ok(()), Ok(())) if fast[..] == dst[..] => Verdict::Same,
                (Ok(()), Ok(())) => Verdict::Differ,
                (Ok(()), Err(_)) => Verdict::FastRefused,
                (Err(_), Ok(())) => Verdict::SlowRefused,
                (Err(_), Err(_)) => Verdict::Same,
            };
            CHECK.note(verdict, dst.len() as u64, slow_ns, fast_ns);
            (kept, verdict)
        }
    }
}

/// Counts of the `verify` mode, for the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub streams: u64,
    pub differ: u64,
    pub fast_refused: u64,
    pub slow_refused: u64,
    pub bytes: u64,
    pub slow_ns: u64,
    pub fast_ns: u64,
}

impl Summary {
    /// Decoded megabytes a second by the current decoder and by this one.
    pub fn speeds(&self) -> (f64, f64) {
        let rate = |ns: u64| if ns == 0 { 0.0 } else { self.bytes as f64 / 1e6 / (ns as f64 / 1e9) };
        (rate(self.slow_ns), rate(self.fast_ns))
    }
}

struct Check {
    streams: AtomicU64,
    differ: AtomicU64,
    fast_refused: AtomicU64,
    slow_refused: AtomicU64,
    bytes: AtomicU64,
    slow_ns: AtomicU64,
    fast_ns: AtomicU64,
}

static CHECK: Check = Check {
    streams: AtomicU64::new(0),
    differ: AtomicU64::new(0),
    fast_refused: AtomicU64::new(0),
    slow_refused: AtomicU64::new(0),
    bytes: AtomicU64::new(0),
    slow_ns: AtomicU64::new(0),
    fast_ns: AtomicU64::new(0),
};

impl Check {
    fn note(&self, verdict: Verdict, bytes: u64, slow_ns: u64, fast_ns: u64) {
        match verdict {
            Verdict::Differ => self.differ.fetch_add(1, Relaxed),
            Verdict::FastRefused => self.fast_refused.fetch_add(1, Relaxed),
            Verdict::SlowRefused => self.slow_refused.fetch_add(1, Relaxed),
            _ => 0,
        };
        self.bytes.fetch_add(bytes, Relaxed);
        self.slow_ns.fetch_add(slow_ns, Relaxed);
        self.fast_ns.fetch_add(fast_ns, Relaxed);
        self.streams.fetch_add(1, Relaxed);
    }
}

/// The `verify` counts so far.
pub fn summary() -> Summary {
    Summary {
        streams: CHECK.streams.load(Relaxed),
        differ: CHECK.differ.load(Relaxed),
        fast_refused: CHECK.fast_refused.load(Relaxed),
        slow_refused: CHECK.slow_refused.load(Relaxed),
        bytes: CHECK.bytes.load(Relaxed),
        slow_ns: CHECK.slow_ns.load(Relaxed),
        fast_ns: CHECK.fast_ns.load(Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beer_texfast::encode;
    use beer_texfast::format::Mode as Format;

    fn tables() -> (crate::texpack::Tables, Tables, beer_texfast::Tables) {
        let bytes = encode::synthetic_tables(3);
        let ours = crate::texpack::Tables::parse_with(&bytes, false).expect("the current decoder reads the tables");
        (ours, Tables::parse(&bytes).unwrap(), beer_texfast::Tables::parse(&bytes).unwrap())
    }

    const FORMATS: [(Format, u8); 6] =
        [(Format::Bc1, 1), (Format::Bc3, 3), (Format::Bc4, 4), (Format::Bc5, 5), (Format::Bc6h, 6), (Format::Bc7, 7)];

    #[test]
    fn the_switch_reads_its_words_and_the_old_bc7_reading_turns_it_off() {
        assert_eq!(mode_of(None, false), Mode::Off);
        assert_eq!(mode_of(Some("0"), false), Mode::Off);
        assert_eq!(mode_of(Some("verify"), false), Mode::Verify);
        assert_eq!(mode_of(Some(" On "), false), Mode::On);
        assert_eq!(mode_of(Some("1"), true), Mode::Off);
    }

    #[test]
    fn both_decoders_write_the_same_bytes_on_whole_streams() {
        let (ours, fast, raw) = tables();
        let mut same = 0;
        for (format, bc) in FORMATS {
            for seed in 1..12u64 {
                for blocks in [64usize, 1000, 4096] {
                    let stream = encode::synthetic(format, seed, blocks, 4096, &raw).0;
                    let mut dst = vec![0u8; blocks * format.block_bytes()];
                    let (result, verdict) = decode_with(Mode::Verify, &fast, bc, &stream, &mut dst, |out| {
                        crate::texpack::decode(bc, &stream, out, &ours)
                    });
                    assert_ne!(verdict, Verdict::Differ, "{format:?} seed {seed} blocks {blocks}");
                    if verdict == Verdict::Same && result.is_ok() {
                        same += 1;
                    }
                }
            }
        }
        assert!(same > 100, "only {same} streams decoded by both");
    }

    #[test]
    fn on_falls_back_to_the_current_decoder_for_a_stream_it_refuses() {
        let (ours, fast, _) = tables();
        let stream = [0xffu8; 3];
        let mut dst = vec![0u8; 8 * 16];
        let mut asked = false;
        let (_, verdict) = decode_with(Mode::On, &fast, 1, &stream, &mut dst, |out| {
            asked = true;
            crate::texpack::decode(1, &stream, out, &ours)
        });
        assert_eq!(verdict, Verdict::FellBack);
        assert!(asked);
    }

    #[test]
    fn off_asks_only_the_current_decoder() {
        let (_, fast, _) = tables();
        let mut dst = vec![0u8; 8];
        let (result, verdict) = decode_with(Mode::Off, &fast, 1, &[], &mut dst, |_| Ok(()));
        assert!(result.is_ok());
        assert_eq!(verdict, Verdict::Unused);
    }
}
