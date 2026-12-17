//! A tone mapper of our own for the HDR picture, before the interface is
//! drawn on it. Off by default: Beer shows the game's own HDR picture.
//!
//! `hdr_tonemap` in settings.ini (or F10, or `BEER_HDR_TONEMAP`, which the
//! settings read as a lock) picks it: `off` (default), `game` (the game's own
//! curve, with the grading below), `renodrt`, `aces`, `dice`, `reinhard`,
//! `renodx` (RenoDX's own RenoDRT and grading) or `psychov` (RenoDX's
//! PsychoV-22 with its upgrade of the game's grade). It runs only when HDR
//! output is on and a tone mapper other than `off` is chosen at the start
//! ([`wanted`]): then the replacements of the game's final composite and of
//! its PQ output, `<hash>.pixel.hdr.dxil` (`shaders/replace/*.pixel.hdr.hlsl`),
//! are loaded in place of the plain ones (`crate::shader_replace`). With HDR
//! off or the tone mapper off at the start, nothing of this is read and the
//! run is exactly as without it.
//!
//! The shaders read their settings from the layer's constants, `b13 space50`,
//! 32 dwords ([`Field`]): a root parameter added to the pipelines of the
//! replacements that bind it (`crate::pipeline::host`) and filled at each of
//! their draws (`crate::draw`). Once loaded, the tone mapper changes at once
//! from F10 ([`ask`]); `off` then gives the game's own picture through the
//! same shaders.
//!
//! The rest is read from the environment once, for testers: the peak
//! `BEER_HDR_PEAK_NITS` (unset: the display's as Windows reports it, or
//! `BEER_HDR_MAX_NITS`), the scene's paper white `BEER_HDR_GAME_NITS` (203;
//! the interface's is `BEER_HDR_PAPER_WHITE`), and the grading
//! `BEER_HDR_EXPOSURE`, `_HIGHLIGHTS`, `_SHADOWS`, `_CONTRAST`, `_SATURATION`,
//! `_HIGHLIGHT_SATURATION`, `_BLOWOUT`, `_FLARE`, `_HUE_CORRECTION`,
//! `_GRADE_STRENGTH`, `_WHITE_CLIP`, `_GAMMA_CORRECTION` (none, 2.2, 2.4),
//! `_HUE_PROCESSOR` (oklab, ictcp, dtucs), `_PER_CHANNEL`,
//! `_BLOWOUT_RESTORATION`, `_SATURATION_CORRECTION`, `_GRADE_HUE_CORRECTION`,
//! `_RENODX_UPGRADE` and `_DITHER`. Each left unset is neutral.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// The register and space of the layer's constants in a replacement.
pub(crate) const LAYER_CONSTANTS_REGISTER: u32 = 13;
pub(crate) const LAYER_CONSTANTS_SPACE: u32 = 50;
/// Their size in dwords.
pub(crate) const LAYER_CONSTANTS_DWORDS: u32 = 32;

/// The dwords, in the order the shaders' `RenoDXConfig` lays them out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Field {
    /// 0 the game's own curve, 1 RenoDRT, 2 ACES, 3 DICE, 4 Reinhard,
    /// 5 RenoDX's RenoDRT, 6 RenoDX's PsychoV-22.
    ToneMapper = 0,
    PeakNits = 1,
    GameNits = 2,
    /// The view heap's slot for a list word with bit 31 set (the layer's
    /// heap view, as the translation names it).
    HeapViewSlot = 3,
    Exposure = 4,
    Highlights = 5,
    Shadows = 6,
    Contrast = 7,
    Saturation = 8,
    HighlightSaturation = 9,
    Blowout = 10,
    Flare = 11,
    HueCorrection = 12,
    GradeStrength = 13,
    /// The screen vignette's strength in HDR: 1 the game's own.
    Vignette = 14,
    /// Above 0.5: the tone mapper runs; else the game's own picture.
    Flags = 15,
    /// RenoDX's own RenoDRT (tone mapper 5): its white clip.
    WhiteClip = 16,
    /// 0 none, 1 sRGB to 2.2, 2 sRGB to 2.4.
    GammaCorrection = 17,
    /// 0 OKLab, 1 ICtCp, 2 darktable UCS.
    HueProcessor = 18,
    /// Above 0.5: per channel.
    PerChannel = 19,
    /// RenoDX's upgrade (tone mappers 5 and 6): how far the game's graded
    /// colour is corrected toward the scene, 0 to 1 each.
    BlowoutRestoration = 20,
    SaturationCorrection = 21,
    GradeHueCorrection = 22,
    /// Above 0.5: RenoDX's upgrade of the game's grade; else the plain
    /// un-compression of its lookup table.
    RenoDxUpgrade = 23,
    /// The HDR10 output's dither where the game's own is off, in 10-bit steps.
    Dither = 24,
    /// Above 0.5: the vignette strength applies outside HDR too (never set here).
    VignetteOverride = 25,
}

const DWORDS: usize = LAYER_CONSTANTS_DWORDS as usize;

static VALUES: [AtomicU32; DWORDS] = [const { AtomicU32::new(0) }; DWORDS];
/// The tone mapper the settings asked for: `ASK_UNSET` until the settings
/// were read, [`OFF`] for off, else the mapper's number.
static ASKED: AtomicU32 = AtomicU32::new(ASK_UNSET);
const ASK_UNSET: u32 = u32::MAX;
const OFF: u32 = u32::MAX - 1;
/// The peak was given (not the display's).
static PEAK_GIVEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static STARTED: std::sync::Once = std::sync::Once::new();
/// Draws of replacements given the constants, since the start.
pub(crate) static DRAWS: AtomicU64 = AtomicU64::new(0);

fn env_f32(name: &str) -> Option<f32> {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite())
}

/// The tone mapper's number for a name; `None` for `off` and unknown names.
pub fn tone_mapper_of(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "game" | "vanilla" => Some(0),
        "renodrt" => Some(1),
        "aces" => Some(2),
        "dice" => Some(3),
        "reinhard" => Some(4),
        "renodx" => Some(5),
        "psychov" => Some(6),
        _ => None,
    }
}

/// The highest tone mapper number.
const LAST_MAPPER: u32 = 6;

fn put(field: Field, value: f32) {
    VALUES[field as usize].store(value.to_bits(), Relaxed);
}

fn get(field: Field) -> f32 {
    f32::from_bits(VALUES[field as usize].load(Relaxed))
}

/// The settings from the environment, once; neutral where none is given.
fn start() {
    STARTED.call_once(|| {
        let peak = env_f32("BEER_HDR_PEAK_NITS").filter(|&n| n > 0.0);
        PEAK_GIVEN.store(peak.is_some(), Relaxed);
        put(Field::PeakNits, peak.unwrap_or(1000.0).clamp(100.0, 10000.0));
        put(Field::GameNits, env_f32("BEER_HDR_GAME_NITS").unwrap_or(203.0).clamp(40.0, 1000.0));
        for (field, name, default, lo, hi) in [
            (Field::Exposure, "BEER_HDR_EXPOSURE", 1.0, 0.05, 8.0),
            (Field::Highlights, "BEER_HDR_HIGHLIGHTS", 1.0, 0.0, 4.0),
            (Field::Shadows, "BEER_HDR_SHADOWS", 1.0, 0.0, 4.0),
            (Field::Contrast, "BEER_HDR_CONTRAST", 1.0, 0.0, 4.0),
            (Field::Saturation, "BEER_HDR_SATURATION", 1.0, 0.0, 4.0),
            (Field::HighlightSaturation, "BEER_HDR_HIGHLIGHT_SATURATION", 1.0, 0.0, 4.0),
            (Field::Blowout, "BEER_HDR_BLOWOUT", 0.0, 0.0, 1.0),
            (Field::Flare, "BEER_HDR_FLARE", 0.0, 0.0, 1.0),
            (Field::HueCorrection, "BEER_HDR_HUE_CORRECTION", 1.0, 0.0, 1.0),
            (Field::GradeStrength, "BEER_HDR_GRADE_STRENGTH", 1.0, 0.0, 2.0),
            (Field::WhiteClip, "BEER_HDR_WHITE_CLIP", 100.0, 1.0, 500.0),
            // RenoDX's upgrade, neutral: nothing moved from the game's grade.
            (Field::BlowoutRestoration, "BEER_HDR_BLOWOUT_RESTORATION", 0.0, 0.0, 1.0),
            (Field::SaturationCorrection, "BEER_HDR_SATURATION_CORRECTION", 1.0, 0.0, 1.0),
            (Field::GradeHueCorrection, "BEER_HDR_GRADE_HUE_CORRECTION", 0.0, 0.0, 1.0),
            (Field::Dither, "BEER_HDR_DITHER", 1.0, 0.0, 4.0),
        ] {
            put(field, env_f32(name).unwrap_or(default).clamp(lo, hi));
        }
        // The game's own vignette strength; the vignette setting (`shader_cache`) still takes it out.
        put(Field::Vignette, 1.0);
        put(Field::VignetteOverride, 0.0);
        let word = |name: &str| std::env::var(name).unwrap_or_default().trim().to_ascii_lowercase();
        put(Field::GammaCorrection, match word("BEER_HDR_GAMMA_CORRECTION").as_str() {
            "2.2" | "1" => 1.0,
            "2.4" | "2" => 2.0,
            _ => 0.0,
        });
        put(Field::HueProcessor, match word("BEER_HDR_HUE_PROCESSOR").as_str() {
            "ictcp" | "1" => 1.0,
            "dtucs" | "darktable" | "2" => 2.0,
            _ => 0.0,
        });
        put(Field::PerChannel, if word("BEER_HDR_PER_CHANNEL") == "1" { 1.0 } else { 0.0 });
        put(Field::RenoDxUpgrade, if matches!(word("BEER_HDR_RENODX_UPGRADE").as_str(), "0" | "off") { 0.0 } else { 1.0 });
        set_mapper(ASKED.load(Relaxed));
        tracing::info!(
            tone_mapper = mapper_name(),
            peak_nits = if peak.is_some() { format!("{}", get(Field::PeakNits)) } else { "the display's".to_owned() },
            game_nits = get(Field::GameNits),
            "HDR tone mapper: on (hdr_tonemap); the composite's HDR replacements read the layer's constants"
        );
    });
}

/// Puts tone mapper `asked` ([`ASKED`]'s encoding) into the constants.
fn set_mapper(asked: u32) {
    let on = asked <= LAST_MAPPER;
    put(Field::Flags, if on { 1.0 } else { 0.0 });
    put(Field::ToneMapper, if on { asked as f32 } else { 0.0 });
}

/// The settings' tone mapper (`hdr_tonemap`): `None` or 0 off, else the
/// choice's value, the mapper's number + 1. Called when the settings are
/// read, before any program is translated, and at each F10 change, which
/// runs at once where the shaders were loaded ([`wanted`]).
pub fn ask(value: Option<f64>) {
    let asked = asked_of(value);
    ASKED.store(asked, Relaxed);
    if STARTED.is_completed() {
        set_mapper(asked);
    }
}

/// [`ASKED`]'s encoding of a choice's value: [`OFF`] for none or 0, else
/// the mapper's number.
fn asked_of(value: Option<f64>) -> u32 {
    match value {
        Some(v) if v.is_finite() && v >= 0.5 => (v.round() as u32 - 1).min(LAST_MAPPER),
        _ => OFF,
    }
}

/// Whether the run loads the tone mapping's replacements: HDR output on and
/// a tone mapper other than off asked for, when the settings were read. False,
/// and not decided, while the settings were not read yet (a start that never
/// reads them, `beer translate`, takes the plain replacements). Decided once.
pub(crate) fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    let asked = ASKED.load(Relaxed);
    if asked == ASK_UNSET {
        return WANTED.get().copied().unwrap_or(false);
    }
    *WANTED.get_or_init(|| {
        let on = asked != OFF && crate::hdr::hdr_enabled();
        if asked != OFF && !on {
            tracing::info!("HDR tone mapper: asked for, but HDR output is off; the game's own picture is kept");
        }
        on
    })
}

/// Whether the tone mapper's shaders are in this run: what F10 needs to
/// change it at once.
pub fn loaded() -> bool {
    wanted()
}

/// The constants for a draw of a replacement that binds them.
pub(crate) fn constants() -> [u32; DWORDS] {
    start();
    let mut values = VALUES.each_ref().map(|v| v.load(Relaxed));
    values[Field::HeapViewSlot as usize] = beer_shader::emit::heap_view_slot();
    // The display's peak as Windows reports it (or `BEER_HDR_MAX_NITS`),
    // unless one was given.
    if !PEAK_GIVEN.load(Relaxed)
        && let Some([_, max, _]) = crate::hdr::display_info()
    {
        values[Field::PeakNits as usize] = max.clamp(100.0, 10000.0).to_bits();
    }
    values
}

fn mapper_name() -> &'static str {
    if get(Field::Flags) < 0.5 {
        return "off";
    }
    ["game", "RenoDRT", "ACES", "DICE", "Reinhard", "RenoDX (RenoDRT)", "RenoDX (PsychoV-22)"]
        .get(get(Field::ToneMapper) as usize)
        .copied()
        .unwrap_or("?")
}

/// For F10: whether the tone mapper runs in this run, and with what.
pub fn status() -> String {
    if !wanted() {
        if !crate::hdr::hdr_enabled() {
            return "Only with HDR output on.".to_owned();
        }
        return "Off: the game's own picture. A tone mapper chosen now runs from the next start.".to_owned();
    }
    let values = constants();
    if get(Field::Flags) < 0.5 {
        return "Off: the game's own picture (through the tone mapper's shaders).".to_owned();
    }
    let peak = f32::from_bits(values[Field::PeakNits as usize]);
    if DRAWS.load(Relaxed) == 0 {
        return format!("{} to {peak:.0} nits, waiting for the game's HDR picture.", mapper_name());
    }
    format!(
        "{} to {peak:.0} nits, scene paper white {:.0}.",
        mapper_name(),
        f32::from_bits(values[Field::GameNits as usize])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The composite variants (`PS_Composite*`) that have an HDR replacement.
    /// The PQ output's two programs are the other HDR replacements.
    const COMPOSITE_VARIANTS: &[&str] = &[
        "04162eaed327d750",
        "0d516ef9c316e80e",
        "21da915f3071c7a5",
        "31d25b75128c30a0",
        "5970ee6dbc47ec61",
        "6318f669e4f17d65",
        "7a5b7c591df68abf",
        "7c649c422f6208e4",
        "7e423c68e6346a24",
        "be9c4e3519c1360a",
        "bfd618d6a92d6fbd",
        "edc1d860ca8cdb6f",
    ];

    #[test]
    fn every_composite_variant_and_the_pq_output_have_an_hdr_replacement_reading_the_constants() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        for hash in COMPOSITE_VARIANTS.iter().chain(&["6c948c6e56430fb7", "76cf21306691cd0c"]) {
            let text = std::fs::read_to_string(folder.join(format!("{hash}.pixel.hdr.hlsl"))).expect(hash);
            assert!(text.contains("register(b13, space50)"), "{hash}");
        }
    }

    #[test]
    fn the_dwords_are_in_the_shaders_order_and_fit() {
        assert_eq!(Field::HeapViewSlot as usize, 3);
        assert_eq!(Field::Flags as usize, 15);
        assert_eq!(Field::VignetteOverride as usize, 25);
        assert!(Field::VignetteOverride as usize + 1 <= DWORDS);
        assert_eq!(COMPOSITE_VARIANTS.len(), 12);
    }

    #[test]
    fn mapper_names_and_choices_agree() {
        assert_eq!(tone_mapper_of("game"), Some(0));
        assert_eq!(tone_mapper_of("RenoDRT"), Some(1));
        assert_eq!(tone_mapper_of("psychov"), Some(LAST_MAPPER));
        assert_eq!(tone_mapper_of("off"), None);
        assert_eq!(tone_mapper_of(""), None);
        // The settings' choices: off 0, then each mapper's number + 1.
        for (name, value) in [("game", 1.0), ("renodrt", 2.0), ("aces", 3.0), ("psychov", 7.0)] {
            assert_eq!(tone_mapper_of(name), Some(value as u32 - 1), "{name}");
            assert_eq!(asked_of(Some(value)), value as u32 - 1, "{name}");
        }
        for off in [None, Some(0.0), Some(f64::NAN), Some(-1.0)] {
            assert_eq!(asked_of(off), OFF);
        }
        assert_eq!(asked_of(Some(99.0)), LAST_MAPPER);
    }
}
