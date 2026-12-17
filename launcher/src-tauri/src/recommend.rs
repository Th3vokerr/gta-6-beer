//! "Recommended for this PC": a setup picked from the graphics card, its video
//! memory, the processor's threads, the memory and the monitor. It is scaled
//! from the PC Beer's defaults were measured on (an RTX 4070 SUPER with 12 GB,
//! 16 threads, 32 GB and a 2560x1440 monitor), and on that PC it gives exactly
//! those defaults.

use serde::Serialize;

use crate::{config::first_console, hardware::Hardware, settings::Values};

/// The reference PC's output, 2560x1440.
const REFERENCE_PIXELS: f64 = 2560.0 * 1440.0;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    /// What the picks are based on, for the notice: "RTX 4070 SUPER · 12 GB · 16 threads · 2560×1440".
    pub basis: String,
    /// Whether the card is one of the known models (the rest get a cautious setup).
    pub known_card: bool,
    /// What on this PC Beer has not been tested on yet ("Radeon graphics", "Intel Arc
    /// graphics", "Intel hybrid processor", "Linux"): its picks are estimates until players report.
    pub experimental: Vec<String>,
    pub console: String,
    pub resolution: String,
    pub preload_threads: String,
    /// DLSS preset: K on RTX 20 and 30 (M and L cost them 12-18% more: no FP8), M on RTX
    /// 40 and 50, L at Ultra Performance there (NVIDIA's own pick for that mode).
    pub dlss_preset: String,
    /// The game's recording threads, by the processor's threads.
    pub subrender_workers: u8,
    /// The texture cache in MB ([`kept_textures_mb`]); `None` leaves the engine's own size.
    pub kept_mips_mb: Option<u64>,
    /// The video memory tier, in GB (6, 8, 12 or 16), 0 when unknown.
    pub tier: u32,
    /// The estimated base frames a second with these settings (before frame generation).
    pub base_fps: u32,
    /// `settings.ini` values; `default` clears a key.
    pub settings: Values,
}

/// The video memory tier of a card with `vram_gb` GB: 6 (under 7 GB), 8
/// (under 9.5), 12 (under 13), 16 (13 and more); 0 when unknown.
pub(crate) fn tier(vram_gb: f64) -> u32 {
    match vram_gb {
        g if g <= 0.0 => 0,
        g if g < 7.0 => 6,
        g if g < 9.5 => 8,
        g if g < 13.0 => 12,
        _ => 16,
    }
}

/// The texture cache for a card of `vram_gb` GB, in MB: what the card has room for besides
/// the game at its picks. The engine's own size is a 24th of its budget, 128 to 512 MB (about
/// 225 MB at 6 GB, 300 at 8, 450 at 12). The reference card's runs held 9.5 of 10.9 GB at its
/// settings (0 stalls), so 1 GB more fits from 10 GB on, with room to spare on bigger cards;
/// under 10 GB the engine's own. The engine drops kept textures by itself when the card's
/// memory runs over its target, so a size too big costs no stutter.
pub(crate) fn kept_textures_mb(vram_gb: f64) -> Option<u64> {
    match vram_gb {
        g if g < 9.5 => None,
        g if g < 13.0 => Some(1024),
        g if g < 20.0 => Some(2048),
        _ => Some(3072),
    }
}

/// The game's recording threads for a processor of `threads`: 6 on 12 or
/// fewer, 7 on 14, 8 on 16 or more (the reference PC's).
pub(crate) fn recording_threads(threads: usize) -> u8 {
    match threads {
        0..=12 => 6,
        13..=15 => 7,
        _ => 8,
    }
}

/// An NVIDIA RTX card's series (20, 30, 40, 50) and speed relative to an RTX
/// 4070 SUPER (100) at the same output, roughly from public raster benchmarks.
/// Laptop parts count at 60%.
pub(crate) fn card(name: &str) -> Option<(u32, f64)> {
    let upper = name.to_ascii_uppercase();
    let rest = &upper[upper.find("RTX ")? + 4..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let model: u32 = digits.parse().ok()?;
    let ti = rest.contains(" TI");
    let sup = rest.contains("SUPER");
    let score: f64 = match (model, ti, sup) {
        (2050, _, _) => 18.0,
        (2060, _, false) => 35.0,
        (2060, _, true) => 40.0,
        (2070, _, false) => 42.0,
        (2070, _, true) => 48.0,
        (2080, false, false) => 52.0,
        (2080, false, true) => 55.0,
        (2080, true, _) => 62.0,
        (3050, _, _) => 25.0,
        (3060, false, _) => 42.0,
        (3060, true, _) => 55.0,
        (3070, false, _) => 62.0,
        (3070, true, _) => 66.0,
        (3080, false, _) => 80.0,
        (3080, true, _) => 88.0,
        (3090, false, _) => 90.0,
        (3090, true, _) => 98.0,
        (4050, _, _) => 35.0,
        (4060, false, _) => 45.0,
        (4060, true, _) => 55.0,
        (4070, false, false) => 82.0,
        (4070, false, true) => 100.0,
        (4070, true, false) => 105.0,
        (4070, true, true) => 115.0,
        (4080, _, false) => 135.0,
        (4080, _, true) => 140.0,
        (4090, _, _) => 180.0,
        (5050, _, _) => 40.0,
        (5060, false, _) => 55.0,
        (5060, true, _) => 65.0,
        (5070, false, _) => 100.0,
        (5070, true, _) => 130.0,
        (5080, _, _) => 150.0,
        (5090, _, _) => 220.0,
        _ => return None,
    };
    let laptop = ["LAPTOP", "MOBILE", "MAX-Q"].iter().any(|word| rest.contains(word));
    Some((model / 100 % 100, if laptop { score * 0.6 } else { score }))
}

/// The maker of a graphics card, and for AMD its generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Maker {
    Nvidia,
    /// RX 6000 (RDNA 2), RX 7000 (RDNA 3), RX 9000 (RDNA 4); 0 when not known.
    Radeon(u32),
    Arc,
    Other,
}

/// How much of its raster speed a card keeps in the title's ray-traced lighting, against
/// an RTX card's: public ray-tracing benchmarks put an RX 9070 XT 60% ahead of an RX 7800
/// XT and 80% ahead of an RX 6800 XT there, at 30% and 45% ahead in raster. Estimates until
/// players report.
fn ray_tracing_share(maker: Maker) -> f64 {
    match maker {
        Maker::Nvidia => 1.0,
        Maker::Radeon(9000) => 0.85,
        Maker::Radeon(7000) => 0.70,
        Maker::Radeon(_) => 0.65,
        Maker::Arc => 0.85,
        Maker::Other => 0.5,
    }
}

/// An AMD Radeon card's generation (6000, 7000, 9000) and raster speed relative to an RTX
/// 4070 SUPER (100) at the same output, roughly from public benchmarks. Laptop parts (an M
/// after the number) count at 60%.
pub(crate) fn radeon(name: &str) -> Option<(u32, f64)> {
    let upper = name.to_ascii_uppercase();
    let rest = &upper[upper.find("RX ")? + 3..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let model: u32 = digits.parse().ok()?;
    let after = &rest[digits.len()..];
    let laptop = after.starts_with('M') || after.starts_with('S') || upper.contains("LAPTOP");
    let xt = after.contains("XT");
    let xtx = after.contains("XTX");
    let gre = after.contains("GRE");
    let score: f64 = match (model, xt, xtx, gre) {
        (6500, _, _, _) => 20.0,
        (6600, false, _, _) => 38.0,
        (6600, true, _, _) => 45.0,
        (6650, _, _, _) => 47.0,
        (6700, false, _, _) => 50.0,
        (6700, true, _, _) => 57.0,
        (6750, _, _, _) => 60.0,
        (6800, false, _, _) => 70.0,
        (6800, true, _, _) => 80.0,
        (6900, _, _, _) => 87.0,
        (6950, _, _, _) => 92.0,
        (7600, false, _, _) => 45.0,
        (7600, true, _, _) => 48.0,
        (7650, _, _, _) => 55.0,
        (7700, _, _, _) => 72.0,
        (7800, _, _, _) => 88.0,
        (7900, _, true, _) => 130.0,
        (7900, _, _, true) => 96.0,
        (7900, true, false, false) => 112.0,
        (7900, false, false, false) => 96.0,
        (9060, _, _, _) => 70.0,
        (9070, false, _, true) => 92.0,
        (9070, false, _, false) => 102.0,
        (9070, true, _, _) => 115.0,
        _ => return None,
    };
    let generation = match model {
        6000..=6999 => 6000,
        7000..=7999 => 7000,
        9000..=9999 => 9000,
        _ => 0,
    };
    Some((generation, if laptop { score * 0.6 } else { score }))
}

/// An AMD card's generation by its PCI device, where its name says nothing (Linux without a
/// name): Navi 21-24 RX 6000, Navi 31-33 RX 7000, Navi 44 and 48 RX 9000.
fn radeon_generation(device: u32) -> u32 {
    match device {
        0x73A0..=0x73FF | 0x7420..=0x743F => 6000,
        0x7440..=0x74FF => 7000,
        0x7550..=0x759F => 9000,
        _ => 0,
    }
}

/// An Intel Arc card's raster speed relative to an RTX 4070 SUPER (100).
pub(crate) fn arc(name: &str) -> Option<f64> {
    let upper = name.to_ascii_uppercase();
    let rest = &upper[upper.find("ARC")? + 3..];
    // "Intel(R) Arc(TM) B580 Graphics": the first word of a letter and three digits.
    let model = rest
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|word| word.len() == 4 && word.as_bytes()[1..].iter().all(u8::is_ascii_digit))?;
    Some(match model {
        "A380" => 18.0,
        "A580" => 38.0,
        "A750" => 42.0,
        "A770" => 46.0,
        "B570" => 45.0,
        "B580" => 50.0,
        _ => return None,
    })
}

/// The card's maker and, when it is a known model, its series or generation and its speed
/// in the title (raster speed times the share it keeps with ray tracing).
fn graphics(hardware: &Hardware) -> (Maker, Option<(u32, f64)>) {
    let gpu = hardware.gpu.as_deref().unwrap_or_default();
    let upper = gpu.to_ascii_uppercase();
    let maker = match hardware.gpu_vendor {
        0x10de => Maker::Nvidia,
        0x1002 => Maker::Radeon(radeon(gpu).map_or_else(|| radeon_generation(hardware.gpu_device), |(g, _)| g)),
        0x8086 => Maker::Arc,
        _ if upper.contains("RTX") || upper.contains("NVIDIA") => Maker::Nvidia,
        _ if upper.contains("RADEON") => Maker::Radeon(radeon(gpu).map_or(0, |(g, _)| g)),
        _ if upper.contains("ARC") => Maker::Arc,
        _ => Maker::Other,
    };
    let known = match maker {
        Maker::Nvidia => card(gpu),
        Maker::Radeon(_) => radeon(gpu),
        Maker::Arc => arc(gpu).map(|score| (0, score)),
        Maker::Other => None,
    };
    (maker, known.map(|(series, score)| (series, score * ray_tracing_share(maker))))
}

/// Whether the title offers `size` (the resolution setting's choices).
fn offered(size: (u32, u32)) -> bool {
    let text = format!("{}x{}", size.0, size.1);
    crate::settings::SETTINGS
        .iter()
        .find(|setting| setting.key == "resolution")
        .is_some_and(|setting| setting.choices.iter().any(|choice| choice.text == text))
}

/// The output for a card of `score` on `monitor`: the largest standard size
/// in the monitor's shape (16:10 for a 16:10 monitor, else 16:9) that fits it
/// and that the card upscales to with Balanced or better; else the smallest.
fn output(score: f64, monitor: Option<(u32, u32)>) -> (u32, u32) {
    let Some((mw, mh)) = monitor else {
        return (2560, 1440);
    };
    let sixteen_ten = (f64::from(mw) / f64::from(mh) - 1.6).abs() < 0.02;
    let steps: &[(u32, u32)] = if sixteen_ten {
        &[(2560, 1600), (1920, 1200), (1680, 1050)]
    } else {
        &[(3840, 2160), (2560, 1440), (1920, 1080)]
    };
    let fitting: Vec<(u32, u32)> =
        steps.iter().copied().filter(|&(w, h)| w <= mw && h <= mh && offered((w, h))).collect();
    fitting
        .iter()
        .copied()
        .find(|&(w, h)| score * REFERENCE_PIXELS / (f64::from(w) * f64::from(h)) >= 60.0)
        .or_else(|| fitting.last().copied())
        .unwrap_or((1920, 1080))
}

/// What the player chose at onboarding; unset fields take the PC's pick.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Choices {
    /// The output, `WxH`.
    pub resolution: Option<String>,
    /// The display's size, `[w, h]`, when the player picked one that is not the primary.
    pub monitor: Option<(u32, u32)>,
    /// The base frame rate to hold before frame generation: 30, 40 or 60.
    pub target_fps: Option<u32>,
    /// Frame generation on (2x) or off.
    pub frame_generation: Option<bool>,
    /// The console profile, `series-s` or `series-x`.
    pub console: Option<String>,
}

/// The base frames a second the reference setup (an RTX 4070 SUPER at 2560x1440, DLSS
/// Quality, Ray Reconstruction on, reflections low) is taken to hold in a busy part of the
/// city, uncapped and before frame generation. An estimate the other figures scale from.
const REFERENCE_FPS: f64 = 40.0;

/// Measured on the reference PC (2026-12-17): DLSS Balanced over Quality +11%; Ray
/// Reconstruction off +12% at Quality, +6% below it. Performance and Ultra Performance follow
/// the render size. Medium reflections over low: an estimate until measured.
const MODE_GAIN: &[(&str, f64)] =
    &[("quality", 1.0), ("balanced", 1.11), ("performance", 1.22), ("ultra performance", 1.40)];
const REFLECTIONS_MEDIUM_COST: f64 = 0.95;

fn mode_gain(mode: &str) -> f64 {
    MODE_GAIN.iter().find(|(m, _)| *m == mode).map_or(1.0, |(_, g)| *g)
}

fn rr_gain(mode: &str, rr: bool) -> f64 {
    match (rr, mode) {
        (true, _) => 1.0,
        (false, "quality") => 1.12,
        (false, _) => 1.06,
    }
}

/// The estimated base frames a second of a card of `score` at `pixels` of output.
fn estimate(score: f64, pixels: f64, mode: &str, rr: bool, reflections_medium: bool) -> f64 {
    let reflections = if reflections_medium { REFLECTIONS_MEDIUM_COST } else { 1.0 };
    REFERENCE_FPS * score / 100.0 * REFERENCE_PIXELS / pixels * mode_gain(mode) * rr_gain(mode, rr) * reflections
}

/// One change of setting a recommendation can make, with its estimated effect: the base fps
/// in percent against the reference setting (Quality, RR on, reflections low, textures full,
/// world 100%), and the video memory in MB.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effect {
    pub key: &'static str,
    pub value: &'static str,
    pub fps_percent: i32,
    pub vram_mb: i32,
}

/// The effect of every value the onboarding may show a change between.
pub fn effects() -> Vec<Effect> {
    let mut list = Vec::new();
    let mut add = |key, value, fps: f64, vram_mb| {
        list.push(Effect { key, value, fps_percent: ((fps - 1.0) * 100.0).round() as i32, vram_mb })
    };
    for (mode, gain) in MODE_GAIN {
        add("upscaler_mode", *mode, *gain, 0);
    }
    add("ray_reconstruction", "on", 1.0, 0);
    add("ray_reconstruction", "off", rr_gain("quality", false), -300);
    add("reflection_quality", "low", 1.0, 0);
    add("reflection_quality", "medium", REFLECTIONS_MEDIUM_COST, 100);
    add("texture_detail", "default", 1.0, 0);
    add("texture_detail", "full", 1.0, 0);
    add("texture_detail", "1 level down", 1.0, -900);
    add("texture_detail", "2 levels down", 1.01, -1600);
    for key in ["draw_scale", "crowd_density", "traffic_density"] {
        add(key, "100%", 1.0, 0);
        add(key, "125%", 0.97, 100);
    }
    // Frame generation doubles the frames shown, not the base ones: no base fps change; the
    // onboarding says so in words (and what it costs in delay and memory).
    add("frame_generation", "off", 1.0, 0);
    add("frame_generation", "2x", 0.92, 400);
    list
}

pub fn recommend(hardware: &Hardware) -> Recommendation {
    recommend_with(hardware, &Choices::default())
}

/// The setup for `hardware`: the reference PC's own (the user's setup Beer's defaults are
/// measured on) where the card holds `choices`' base fps with it; a faster card keeps that
/// detail and has the rest as frames; a slower one steps down DLSS first, then Ray
/// Reconstruction, until it holds the target. Textures follow the video memory, frame
/// generation the player's choice (else the memory).
pub fn recommend_with(hardware: &Hardware, choices: &Choices) -> Recommendation {
    let gpu = hardware.gpu.as_deref().unwrap_or_default();
    let (maker, known) = graphics(hardware);
    let (series, score) = known.unwrap_or((0, 50.0 * ray_tracing_share(maker)));
    let monitor = choices.monitor.or(hardware.monitor);
    let (w, h) = choices
        .resolution
        .as_deref()
        .and_then(|r| r.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .filter(|&size| offered(size))
        .unwrap_or_else(|| output(score, monitor));
    let pixels = f64::from(w) * f64::from(h);
    let target = f64::from(choices.target_fps.unwrap_or(30).clamp(30, 60));
    let threads = hardware.logical_cores;
    // The game's recording threads run on the fastest cores (`BEER_CORES=fast`): on a hybrid
    // Intel processor that is its performance cores' threads, not all of them.
    let fast_threads = hardware.fast_threads.filter(|&n| n > 0).unwrap_or(threads);
    let ram_gb = hardware.ram_bytes.map_or(0.0, |bytes| bytes as f64 / (1u64 << 30) as f64);
    let vram_gb = hardware.vram_bytes.map_or(0.0, |bytes| bytes as f64 / (1u64 << 30) as f64);
    let tier = tier(vram_gb);

    // By the card's memory: 6 GB textures two levels down, no frame generation and no Ray
    // Reconstruction; 8 GB one level down and no Ray Reconstruction (each takes video memory
    // such a card does not have).
    let (texture, tier_frame_generation, rr_fits) = match tier {
        6 => ("2 levels down", false, false),
        8 => ("1 level down", true, false),
        _ => ("default", true, true),
    };
    let nvidia = maker == Maker::Nvidia;
    // Ray Reconstruction is NVIDIA's (RTX 40 and 50: on RTX 20 and 30 it costs 17-29%).
    let rr_allowed = rr_fits && nvidia && series >= 40;
    // DLSS first (Quality, Balanced, Performance), then Ray Reconstruction off; Ultra
    // Performance only at 4K and up.
    let mut rungs: Vec<(&str, bool)> = ["quality", "balanced", "performance"].map(|mode| (mode, rr_allowed)).to_vec();
    if rr_allowed {
        rungs.push(("performance", false));
    }
    if pixels >= 3840.0 * 2160.0 {
        rungs.push(("ultra performance", false));
    }
    // The same frames to detail as the reference PC: with its whole setup (reflections
    // medium) it holds about 38 uncapped under the game's 30 cap, a quarter to spare, which
    // keeps its 1% lows steady. Every card keeps that share over its target, stepping down
    // DLSS, then Ray Reconstruction; reflections go to medium only where that share stays.
    let needed = REFERENCE_FPS * REFLECTIONS_MEDIUM_COST * target / 30.0 - 0.05;
    let held = |&(m, rr): &(&str, bool)| estimate(score, pixels, m, rr, false) >= needed;
    let (mode, rr) = rungs.iter().copied().find(held).unwrap_or(*rungs.last().expect("a rung"));
    let reflections_medium = estimate(score, pixels, mode, rr, true) >= needed;
    let frame_generation = choices.frame_generation.unwrap_or(tier_frame_generation);

    let mut settings = Values::new();
    // Each maker's own upscaler and frame generator: FSR on Radeon (the runtime takes FSR 4
    // where the driver has it, else 3.1), XeSS on Intel Arc. Reflex is NVIDIA's.
    let (upscaler, generator) = match maker {
        Maker::Radeon(_) => ("fsr", "fsr"),
        Maker::Arc => ("xess", "xess"),
        Maker::Nvidia | Maker::Other => ("dlss", "dlss"),
    };
    for (key, value) in [
        ("upscaler", upscaler),
        ("upscaler_mode", mode),
        ("upscaler_sharpening", "0.4"),
        ("ray_reconstruction", if rr { "on" } else { "off" }),
        ("frame_generation", if frame_generation { "2x" } else { "off" }),
        ("frame_generator", generator),
        ("reflex", if nvidia { "on" } else { "off" }),
        ("reflection_quality", if reflections_medium { "medium" } else { "low" }),
        ("draw_scale", "100%"),
        ("crowd_density", "100%"),
        ("traffic_density", "100%"),
        ("texture_detail", texture),
        ("depth_of_field", "off"),
        // The game's own look (`color_filter` off would take its tint away).
        ("color_filter", "default"),
    ] {
        settings.insert(key.into(), value.into());
    }

    let mut basis = Vec::new();
    basis.push(gpu.trim_start_matches("NVIDIA ").trim_start_matches("GeForce ").trim_start_matches("AMD ").to_owned());
    if vram_gb > 0.0 {
        basis.push(if hardware.vram_test { format!("{} GB (test)", vram_gb.round()) } else { format!("{} GB", vram_gb.round()) });
    }
    basis.push(format!("{threads} threads"));
    if let Some((mw, mh)) = monitor {
        basis.push(format!("{mw}×{mh}"));
    }
    let mut experimental = Vec::new();
    match maker {
        Maker::Radeon(_) => experimental.push("Radeon graphics".to_owned()),
        Maker::Arc => experimental.push("Intel Arc graphics".to_owned()),
        _ => {}
    }
    let intel_cpu = hardware.cpu.as_deref().is_some_and(|cpu| cpu.to_ascii_uppercase().contains("INTEL"));
    if intel_cpu && fast_threads < threads {
        experimental.push("Intel hybrid processor".to_owned());
    }
    if cfg!(target_os = "linux") {
        experimental.push("Linux".to_owned());
    }
    // RX 6000 and Arc trace rays slowly: the Series S profile's lighter ray tracing.
    let pc_console = if matches!(maker, Maker::Radeon(6000) | Maker::Arc) { "series-s" } else { first_console(hardware.vram_bytes) };
    // The player's choice wins (the setup warns about Series X under 12 GB).
    let console = match choices.console.as_deref() {
        Some(chosen @ ("series-s" | "series-x")) => chosen,
        _ => pc_console,
    };
    let dlss_preset = match (series, mode) {
        (20 | 30, _) => "K",
        (_, "ultra performance") => "L",
        _ => "M",
    };
    Recommendation {
        basis: basis.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · "),
        known_card: known.is_some(),
        experimental,
        console: console.into(),
        resolution: format!("{w}x{h}"),
        preload_threads: if threads >= 12 && ram_gb >= 24.0 { "high" } else { "auto" }.into(),
        dlss_preset: if nvidia { dlss_preset } else { "M" }.into(),
        subrender_workers: recording_threads(fast_threads),
        kept_mips_mb: kept_textures_mb(vram_gb),
        tier,
        base_fps: estimate(score, pixels, mode, rr, reflections_medium).round() as u32,
        settings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LaunchOptions;

    fn pc(gpu: &str, vram_gb: u64, threads: usize, ram_gb: u64, monitor: (u32, u32)) -> Hardware {
        Hardware::for_test(gpu, (vram_gb << 30) as usize, threads, ram_gb << 30, monitor)
    }

    #[test]
    fn the_texture_cache_grows_with_the_cards_memory() {
        assert_eq!(kept_textures_mb(5.9), None);
        assert_eq!(kept_textures_mb(8.0), None);
        assert_eq!(kept_textures_mb(10.0), Some(1024));
        assert_eq!(kept_textures_mb(11.99), Some(1024));
        assert_eq!(kept_textures_mb(16.0), Some(2048));
        assert_eq!(kept_textures_mb(24.0), Some(3072));
        assert_eq!(recommend(&pc("NVIDIA GeForce RTX 4060", 8, 16, 32, (1920, 1080))).kept_mips_mb, None);
    }

    #[test]
    fn the_reference_pc_gets_exactly_the_defaults() {
        // An RTX 4070 SUPER reports a little under 12 GiB of dedicated memory.
        let mut reference = pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (2560, 1440));
        reference.vram_bytes = Some(12_878_610_432);
        let picked = recommend(&reference);
        let defaults = LaunchOptions::default();
        assert_eq!(picked.console, defaults.console);
        assert_eq!(picked.resolution, defaults.resolution);
        assert_eq!(picked.preload_threads, defaults.preload_threads);
        assert_eq!(picked.dlss_preset, defaults.dlss_preset);
        assert_eq!(picked.subrender_workers, defaults.subrender_workers);
        assert_eq!(picked.tier, 12);
        assert_eq!(picked.kept_mips_mb, Some(1024), "the reference player's own texture cache");
        for (key, value) in crate::settings::STARTING {
            if let Some(picked) = picked.settings.get(*key) {
                assert_eq!(picked, value, "{key}");
            }
        }
        for (key, value) in &picked.settings {
            let starting = crate::settings::STARTING.iter().find(|(k, _)| k == key).map_or("default", |(_, v)| v);
            assert_eq!(value, starting, "{key} differs from the defaults");
        }
        assert!(picked.known_card);
        assert_eq!(picked.basis, "RTX 4070 SUPER · 12 GB · 16 threads · 2560×1440");
        assert_eq!(picked.base_fps, 38);
        // The game's own look.
        assert_eq!(picked.settings["color_filter"], "default");
    }

    fn aiming(hardware: &Hardware, target_fps: u32) -> Recommendation {
        recommend_with(hardware, &Choices { target_fps: Some(target_fps), ..Choices::default() })
    }

    #[test]
    fn a_higher_target_steps_down_dlss_first_then_ray_reconstruction() {
        let reference = pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (2560, 1440));
        let at = |fps| {
            let picked = aiming(&reference, fps);
            (picked.settings["upscaler_mode"].clone(), picked.settings["ray_reconstruction"].clone(), picked.base_fps)
        };
        assert_eq!(at(30), ("quality".into(), "on".into(), 38));
        // 40 needs a third more than 30, as the reference keeps over 30.
        assert_eq!(at(40), ("performance".into(), "off".into(), 52));
        assert_eq!(at(60), ("performance".into(), "off".into(), 52));
        // Reflections stay low where the target leaves no room for medium.
        assert_eq!(aiming(&reference, 40).settings["reflection_quality"], "low");
        // The world and the textures stay at the reference's.
        assert_eq!(aiming(&reference, 60).settings["draw_scale"], "100%");
        assert_eq!(aiming(&reference, 60).settings["texture_detail"], "default");
    }

    #[test]
    fn slower_cards_get_lighter_settings() {
        let picked = recommend(&pc("NVIDIA GeForce RTX 3060", 12, 12, 16, (2560, 1440)));
        assert_eq!(picked.resolution, "1920x1080");
        // The reference's quarter to spare over 30 asks Performance of it.
        assert_eq!(picked.settings["upscaler_mode"], "performance");
        assert!(picked.base_fps >= 38);
        assert_eq!(picked.settings["ray_reconstruction"], "off");
        assert_eq!(picked.settings["reflection_quality"], "low");
        assert_eq!(picked.settings["draw_scale"], "100%");
        assert_eq!(picked.preload_threads, "auto");

        let picked = recommend(&pc("NVIDIA GeForce RTX 4060 Laptop GPU", 8, 16, 16, (1920, 1080)));
        assert_eq!(picked.console, "series-s");
        assert_eq!(picked.resolution, "1920x1080");
        assert_eq!(picked.settings["upscaler_mode"], "performance");
        // It cannot hold 30: the onboarding shows the estimate under the target.
        assert!(picked.base_fps < 30);

        let picked = recommend(&pc("NVIDIA GeForce RTX 3050", 8, 8, 16, (1920, 1080)));
        assert_eq!(picked.settings["upscaler_mode"], "performance");

        // A 16:10 monitor gets a 16:10 output.
        let picked = recommend(&pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (2560, 1600)));
        assert_eq!(picked.resolution, "2560x1600");

        let picked = recommend(&pc("NVIDIA GeForce RTX 2060", 6, 8, 16, (1920, 1080)));
        assert_eq!(picked.settings["texture_detail"], "2 levels down");
    }

    #[test]
    fn each_memory_tier_gets_its_row() {
        // 6 GB: Series S, textures two levels down, no frame generation, no RR.
        let six = recommend(&pc("NVIDIA GeForce RTX 3060 Laptop GPU", 6, 12, 16, (1920, 1080)));
        assert_eq!((six.tier, six.console.as_str()), (6, "series-s"));
        assert_eq!(six.settings["texture_detail"], "2 levels down");
        assert_eq!(six.settings["frame_generation"], "off");
        assert_eq!(six.settings["ray_reconstruction"], "off");
        assert_eq!(six.dlss_preset, "K");
        assert_eq!(six.subrender_workers, 6);
        // 8 GB: Series S, one level down, frame generation 2x, no RR even on an RTX 40.
        let eight = recommend(&pc("NVIDIA GeForce RTX 4060 Ti", 8, 16, 32, (2560, 1440)));
        assert_eq!((eight.tier, eight.console.as_str()), (8, "series-s"));
        assert_eq!(eight.settings["texture_detail"], "1 level down");
        assert_eq!(eight.settings["frame_generation"], "2x");
        assert_eq!(eight.settings["ray_reconstruction"], "off");
        assert_eq!(eight.dlss_preset, "M");
        // 12 GB on an older card: Series X, full textures, preset K, no RR (RTX 40 and up).
        let twelve = recommend(&pc("NVIDIA GeForce RTX 3080 Ti", 12, 14, 32, (2560, 1440)));
        assert_eq!((twelve.tier, twelve.console.as_str()), (12, "series-x"));
        assert_eq!(twelve.settings["texture_detail"], "default");
        assert_eq!(twelve.settings["ray_reconstruction"], "off");
        assert_eq!(twelve.dlss_preset, "K");
        assert_eq!(twelve.subrender_workers, 7);
        // 16 GB: Series X, RR on an RTX 40.
        let sixteen = recommend(&pc("NVIDIA GeForce RTX 4080 SUPER", 16, 24, 32, (2560, 1440)));
        assert_eq!((sixteen.tier, sixteen.console.as_str()), (16, "series-x"));
        assert_eq!(sixteen.settings["ray_reconstruction"], "on");
        assert_eq!(sixteen.settings["frame_generation"], "2x");
        assert_eq!(sixteen.subrender_workers, 8);
    }

    #[test]
    fn faster_cards_keep_the_reference_detail_and_have_more_frames() {
        let reference = recommend(&pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (2560, 1440)));
        let faster = recommend(&pc("NVIDIA GeForce RTX 4080 SUPER", 16, 24, 32, (2560, 1440)));
        for key in ["upscaler_mode", "ray_reconstruction", "reflection_quality", "draw_scale", "crowd_density", "traffic_density"] {
            assert_eq!(faster.settings[key], reference.settings[key], "{key}");
        }
        assert!(faster.base_fps > reference.base_fps);

        let picked = recommend(&pc("NVIDIA GeForce RTX 4090", 24, 32, 64, (3840, 2160)));
        assert_eq!(picked.resolution, "3840x2160");
        // At 4K it keeps the reference's share with Performance and RR on.
        assert_eq!(picked.settings["upscaler_mode"], "performance");
        assert_eq!(picked.settings["ray_reconstruction"], "on");
        assert_eq!(picked.dlss_preset, "M");
        assert_eq!(picked.console, "series-x");

        // The reference card on a 4K monitor stays at 1440p.
        let picked = recommend(&pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (3840, 2160)));
        assert_eq!(picked.resolution, "2560x1440");
    }

    #[test]
    fn the_players_choices_come_first() {
        let reference = pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (2560, 1440));
        let chose = |choices: Choices| recommend_with(&reference, &choices);
        let picked = chose(Choices { resolution: Some("1920x1080".into()), ..Choices::default() });
        assert_eq!(picked.resolution, "1920x1080");
        assert!(picked.base_fps > 38);
        // A size the game does not offer: the PC's pick.
        assert_eq!(chose(Choices { resolution: Some("1234x567".into()), ..Choices::default() }).resolution, "2560x1440");
        let off = chose(Choices { frame_generation: Some(false), ..Choices::default() });
        assert_eq!(off.settings["frame_generation"], "off");
        // On a 6 GB card the player may still turn it on (the onboarding warns).
        let six = pc("NVIDIA GeForce RTX 2060", 6, 8, 16, (1920, 1080));
        let on = recommend_with(&six, &Choices { frame_generation: Some(true), ..Choices::default() });
        assert_eq!(on.settings["frame_generation"], "2x");
        // The display picked: its size, not the primary's.
        let picked = chose(Choices { monitor: Some((1920, 1080)), ..Choices::default() });
        assert_eq!(picked.resolution, "1920x1080");
        assert!(picked.basis.ends_with("1920×1080"));
    }

    #[test]
    fn every_effect_is_a_choice_the_game_offers() {
        for effect in effects() {
            let setting = crate::settings::SETTINGS.iter().find(|s| s.key == effect.key).expect(effect.key);
            assert!(
                effect.value == "default" || setting.choices.iter().any(|c| c.text == effect.value),
                "{} {}",
                effect.key,
                effect.value
            );
        }
        let rr_off = effects().into_iter().find(|e| e.key == "ray_reconstruction" && e.value == "off").unwrap();
        assert_eq!(rr_off.fps_percent, 12);
    }

    #[test]
    fn cards_are_read_from_their_names() {
        assert_eq!(card("NVIDIA GeForce RTX 4070 Ti SUPER"), Some((40, 115.0)));
        assert_eq!(card("NVIDIA GeForce RTX 3080 Ti"), Some((30, 88.0)));
        assert_eq!(card("NVIDIA GeForce RTX 5090"), Some((50, 220.0)));
        assert_eq!(card("NVIDIA GeForce RTX 3070 Laptop GPU"), Some((30, 62.0 * 0.6)));
        assert_eq!(card("NVIDIA RTX A4000"), None);
        assert_eq!(card("AMD Radeon RX 7900 XTX"), None);
        let mut unknown = pc("Matrox G200eR2", 0, 16, 32, (2560, 1440));
        unknown.gpu_vendor = 0x102b;
        assert!(!recommend(&unknown).known_card);
        assert_eq!(radeon("AMD Radeon RX 7900 XTX"), Some((7000, 130.0)));
        assert_eq!(radeon("AMD Radeon RX 7900 XT"), Some((7000, 112.0)));
        assert_eq!(radeon("AMD Radeon RX 9070 XT"), Some((9000, 115.0)));
        assert_eq!(radeon("AMD Radeon RX 6800 XT"), Some((6000, 80.0)));
        assert_eq!(radeon("AMD Radeon RX 7600M XT"), Some((7000, 48.0 * 0.6)));
        assert_eq!(arc("Intel(R) Arc(TM) B580 Graphics"), Some(50.0));
        assert_eq!((radeon_generation(0x73DF), radeon_generation(0x744C), radeon_generation(0x7550)), (6000, 7000, 9000));
    }

    #[test]
    fn radeon_and_arc_get_their_makers_upscalers_and_are_experimental() {
        let picked = recommend(&pc("AMD Radeon RX 9070 XT", 16, 16, 32, (2560, 1440)));
        assert!(picked.known_card);
        assert_eq!(picked.settings["upscaler"], "fsr");
        assert_eq!(picked.settings["frame_generator"], "fsr");
        assert_eq!(picked.settings["ray_reconstruction"], "off");
        assert_eq!(picked.settings["reflex"], "off");
        assert_eq!(picked.console, "series-x");
        assert_eq!(picked.experimental, ["Radeon graphics"]);
        assert_eq!(picked.basis, "Radeon RX 9070 XT · 16 GB · 16 threads · 2560×1440");
        // Ray tracing costs a Radeon more than its raster speed says: an RX 7900 XTX steps
        // further down than an RTX 4080 SUPER of about the same raster speed.
        let radeon_pick = recommend(&pc("AMD Radeon RX 7900 XTX", 24, 16, 32, (2560, 1440)));
        let geforce = recommend(&pc("NVIDIA GeForce RTX 4080 SUPER", 16, 16, 32, (2560, 1440)));
        assert!(radeon_pick.base_fps < geforce.base_fps, "{} {}", radeon_pick.base_fps, geforce.base_fps);
        // RX 6000 traces rays slowly: the Series S profile even with 16 GB.
        assert_eq!(recommend(&pc("AMD Radeon RX 6800 XT", 16, 16, 32, (2560, 1440))).console, "series-s");
        // An AMD card Linux names only by its PCI device still is a Radeon of its generation.
        let mut linux = pc("AMD graphics (PCI 1002:744c)", 24, 16, 32, (2560, 1440));
        linux.gpu_vendor = 0x1002;
        linux.gpu_device = 0x744c;
        let picked = recommend(&linux);
        assert_eq!(picked.settings["upscaler"], "fsr");
        assert!(!picked.known_card);
        let arc_pick = recommend(&pc("Intel(R) Arc(TM) B580 Graphics", 12, 12, 32, (1920, 1080)));
        assert_eq!((arc_pick.settings["upscaler"].as_str(), arc_pick.settings["frame_generator"].as_str()), ("xess", "xess"));
        assert_eq!(arc_pick.console, "series-s");
        let chosen = |console: &str| Choices { console: Some(console.into()), ..Choices::default() };
        let eight = pc("NVIDIA GeForce RTX 4060", 8, 16, 32, (1920, 1080));
        assert_eq!(recommend_with(&eight, &chosen("series-x")).console, "series-x", "the player's choice wins");
        assert_eq!(recommend_with(&eight, &chosen("series-q")).console, "series-s", "an unknown one is the PC's pick");
        let big = pc("NVIDIA GeForce RTX 4090", 24, 32, 64, (3840, 2160));
        assert_eq!(recommend_with(&big, &chosen("series-s")).console, "series-s");
        assert_eq!(arc_pick.experimental, ["Intel Arc graphics"]);
    }

    #[test]
    fn a_hybrid_intel_processor_counts_its_performance_cores() {
        // A Core i5-13600K: 6 performance cores (12 threads) and 8 efficiency cores.
        let mut hybrid = pc("NVIDIA GeForce RTX 4070 SUPER", 12, 20, 32, (2560, 1440));
        hybrid.cpu = Some("13th Gen Intel(R) Core(TM) i5-13600K".into());
        hybrid.fast_threads = Some(12);
        let picked = recommend(&hybrid);
        assert_eq!(picked.subrender_workers, 6);
        assert_eq!(picked.experimental, ["Intel hybrid processor"]);
        // A uniform processor: every thread counts, nothing experimental.
        let mut ryzen = pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (2560, 1440));
        ryzen.cpu = Some("AMD Ryzen 7 7800X3D 8-Core Processor".into());
        ryzen.fast_threads = Some(16);
        let picked = recommend(&ryzen);
        assert_eq!(picked.subrender_workers, 8);
        assert!(picked.experimental.is_empty());
    }

    #[test]
    fn ultra_performance_takes_preset_l_on_rtx_40_and_50_and_k_stays_on_rtx_20_and_30() {
        let reference = pc("NVIDIA GeForce RTX 4070 SUPER", 12, 16, 32, (3840, 2160));
        let picked = recommend_with(&reference, &Choices { resolution: Some("3840x2160".into()), ..Choices::default() });
        assert_eq!(picked.settings["upscaler_mode"], "ultra performance");
        assert_eq!(picked.dlss_preset, "L");
        let older = pc("NVIDIA GeForce RTX 3070", 8, 16, 32, (3840, 2160));
        let picked = recommend_with(&older, &Choices { resolution: Some("3840x2160".into()), ..Choices::default() });
        assert_eq!(picked.settings["upscaler_mode"], "ultra performance");
        assert_eq!(picked.dlss_preset, "K");
    }

    #[test]
    fn a_test_memory_size_shows_in_the_basis() {
        let mut six = pc("NVIDIA GeForce RTX 4070 SUPER", 6, 16, 32, (2560, 1440));
        six.vram_test = true;
        let picked = recommend(&six);
        assert_eq!(picked.tier, 6);
        assert!(picked.basis.contains("6 GB (test)"), "{}", picked.basis);
    }
}
