//! Panels of text the layer draws over the frame it presents: the settings
//! menu (`beer_hle::settings`) in the middle, the performance panel
//! ([`perf`]) in a corner (`BEER_PERF_CORNER`, top left unless asked
//! otherwise), and the pipelines' progress (`crate::pipeline`) in the top
//! left corner (below the performance panel when that is there too), each
//! shown and hidden on its own.
//! Drawn on the host side, at the output size, after the title's frame is
//! copied into the swap chain's buffer.
//!
//! A panel is opaque. It is drawn into pixels on the processor once per
//! change of its content, into an upload buffer of its own, and each
//! present while it shows copies that buffer into the back buffer
//! (`CopyTextureRegion`), on either path a picture reaches the swap chain
//! by (`Host::present`, and frame generation's own presents). With none
//! shown, the present reads one flag and nothing else is done; nothing runs
//! on the recording threads. The performance panel is rasterized and
//! uploaded by its own worker, so a present only records the copy.

mod font;
pub mod advisor;
mod heat;
pub mod perf;

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The colour of a span of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Text,
    Dim,
    /// A value as it stands.
    Value,
    /// A value fixed elsewhere (by the environment).
    Fixed,
    /// "Takes effect at once".
    Now,
    /// "Takes effect at the next start".
    Later,
    /// A colour of its own (the performance panel's memory pools).
    Rgb([u8; 3]),
}

/// What a row is, which sets its height and its background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Plain,
    /// The panel's title row.
    Title,
    /// The row the cursor is on.
    Selected,
    /// A thin row with a line across.
    Rule,
    /// A bar graph across the row, oldest bar first, the newest against
    /// the right margin: each bar's height (255 the row's) and colour.
    /// Its spans are not drawn.
    Bars(Vec<(u8, Tone)>),
    /// A row of two lines' height whose first span is drawn at twice the
    /// size (each of its characters takes two columns); the other spans
    /// stand on its baseline.
    Head,
    /// A thin bar across the row, `thick` pixels high before scaling, a
    /// pixel below the row's top: a dim track, the parts laid on it from
    /// the left (each's length in 65,535ths of the track, and its colour),
    /// and a light mark across the row's height at `mark` (the same
    /// scale). The row is three pixels higher than the bar. Its spans are
    /// not drawn.
    Meter { parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8 },
}

/// Text at a column of the panel's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub column: u16,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub band: Band,
    pub spans: Vec<Span>,
}

/// A panel: rows of spans on a grid `columns` characters wide (what is
/// past the edge is cut).
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub columns: u16,
    pub rows: Vec<Row>,
}

/// A place a panel is drawn at, each with a panel of its own: the middle
/// of the output (the menu's, [`show`]), the performance panel's corner
/// ([`show_in_corner`], [`PerfCorner`]) and its top left corner
/// ([`show_at_top`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Middle = 0,
    Corner = 1,
    Top = 2,
}

const PLACES: [Place; 3] = [Place::Middle, Place::Corner, Place::Top];

/// A place's panel: whether it shows, and the panel with its number (one
/// more at each show, over all places).
struct Slot {
    shown: AtomicBool,
    panel: Mutex<Option<(u64, Panel)>>,
}

static SLOTS: [Slot; 3] = [const { Slot { shown: AtomicBool::new(false), panel: Mutex::new(None) } }; 3];
/// Whether any panel shows: the one thing the present reads while none does.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Held while a place's flag and [`SHOWN`] change together, so that one
/// place hiding does not clear [`SHOWN`] while the other is being shown.
static CHANGING: Mutex<()> = Mutex::new(());
static NUMBER: AtomicU64 = AtomicU64::new(0);

fn put(place: Place, panel: Panel) {
    let slot = &SLOTS[place as usize];
    let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    *slot.panel.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, panel));
    mark_shown(place);
}

fn mark_shown(place: Place) {
    let slot = &SLOTS[place as usize];
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    slot.shown.store(true, Ordering::Release);
    SHOWN.store(true, Ordering::Release);
}

fn take_away(place: Place) {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    SLOTS[place as usize].shown.store(false, Ordering::Release);
    SHOWN.store(SLOTS.iter().any(|s| s.shown.load(Ordering::Acquire)), Ordering::Release);
}

/// Shows `panel` in the middle from the next present on, in place of the
/// one shown there.
pub fn show(panel: Panel) {
    put(Place::Middle, panel);
}

/// Shows no panel in the middle from the next present on.
pub fn hide() {
    take_away(Place::Middle);
}

/// The performance panel's (F9) size, a percent of its size at the
/// monitor's text scale; the heat rows of DLSS 5 are part of it.
static PANEL_PERCENT: AtomicU32 = AtomicU32::new(100);

/// Draws the performance panel at `percent` (75 to 200) from its next
/// drawing on.
pub fn ask_panel_scale(percent: u32) {
    PANEL_PERCENT.store(percent.clamp(75, 200), Ordering::Relaxed);
}

/// The performance panel's size as asked, before fitting it to the output.
pub fn panel_scale() -> u32 {
    PANEL_PERCENT.load(Ordering::Relaxed)
}

/// Shows `panel` in the performance panel's corner ([`PerfCorner`]) from
/// the next present on, in place of the one shown there.
pub(crate) fn show_in_corner(panel: Panel) {
    put(Place::Corner, panel);
}

/// Shows no panel in the corner from the next present on.
pub(crate) fn hide_corner() {
    take_away(Place::Corner);
}

/// Whether the top place holds the advisor's alert (`advisor`) rather than
/// the pipelines' progress: each hides only its own panel there, and the
/// progress takes the place over an alert.
static ALERT_ON_TOP: AtomicBool = AtomicBool::new(false);

/// Shows `panel` in the top left corner from the next present on, in
/// place of the one shown there.
pub(crate) fn show_at_top(panel: Panel) {
    let _changing = TOP_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    ALERT_ON_TOP.store(false, Ordering::Relaxed);
    put(Place::Top, panel);
}

/// Shows no panel at the top from the next present on, unless an alert
/// holds the place.
pub(crate) fn hide_top() {
    let _changing = TOP_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    if !ALERT_ON_TOP.load(Ordering::Relaxed) {
        take_away(Place::Top);
    }
}

/// Held while the top place changes hands.
static TOP_OWNER: Mutex<()> = Mutex::new(());

/// Shows an alert at the top unless the pipelines' progress shows there;
/// whether it shows.
pub(crate) fn show_alert_at_top(panel: Panel) -> bool {
    let _changing = TOP_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    let progress = SLOTS[Place::Top as usize].shown.load(Ordering::Acquire) && !ALERT_ON_TOP.load(Ordering::Relaxed);
    if progress {
        return false;
    }
    ALERT_ON_TOP.store(true, Ordering::Relaxed);
    put(Place::Top, panel);
    true
}

/// Takes the alert away, if it holds the top place.
pub(crate) fn hide_alert_at_top() {
    let _changing = TOP_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    if ALERT_ON_TOP.swap(false, Ordering::Relaxed) {
        take_away(Place::Top);
    }
}

/// Whether the alert shows at the top now.
pub(crate) fn alert_on_top() -> bool {
    ALERT_ON_TOP.load(Ordering::Relaxed) && SLOTS[Place::Top as usize].shown.load(Ordering::Acquire)
}

/// The corner of the output the performance panel is drawn in:
/// `BEER_PERF_CORNER=top-left|top-right|bottom-left|bottom-right` (read
/// once), top left when unset or not one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PerfCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl PerfCorner {
    fn parse(value: Option<&str>) -> PerfCorner {
        let value = value.map(|v| v.trim().to_ascii_lowercase().replace(['_', ' '], "-"));
        match value.as_deref() {
            Some("top-right") => PerfCorner::TopRight,
            Some("bottom-left") => PerfCorner::BottomLeft,
            Some("bottom-right") => PerfCorner::BottomRight,
            _ => PerfCorner::TopLeft,
        }
    }

    fn chosen() -> PerfCorner {
        static CORNER: OnceLock<PerfCorner> = OnceLock::new();
        *CORNER.get_or_init(|| {
            let value = std::env::var("BEER_PERF_CORNER").ok();
            let corner = PerfCorner::parse(value.as_deref());
            tracing::debug!(?corner, asked = value.as_deref().unwrap_or(""), "overlay: the performance panel's corner (BEER_PERF_CORNER)");
            corner
        })
    }

    /// Where a panel of `size` goes in this corner of an output of `out`,
    /// `inset` from its edges.
    fn at(self, (width, height): (u32, u32), inset: u32, (w, h): (u32, u32)) -> (u32, u32) {
        let right = width.saturating_sub(w + inset);
        let bottom = height.saturating_sub(h + inset);
        match self {
            PerfCorner::TopLeft => (inset, inset),
            PerfCorner::TopRight => (right, inset),
            PerfCorner::BottomLeft => (inset, bottom),
            PerfCorner::BottomRight => (right, bottom),
        }
    }
}

/// The places of the performance panel (`perf`, its size) and of the
/// progress panel (`top`) in an output of `out`, `inset` between a panel
/// and the output's edges; `None` for a panel not shown or that does not
/// fit. The progress panel is at the top left. A performance panel at the
/// top left too goes there, with the progress panel below it an inset
/// further down; when the two do not fit one above the other, the progress
/// panel keeps the top left and the performance panel takes the next
/// corner down (else the top right) where it does not cover it.
fn panel_places(
    corner: PerfCorner,
    out: (u32, u32),
    inset: u32,
    perf: Option<(u32, u32)>,
    top: Option<(u32, u32)>,
) -> (Option<(u32, u32)>, Option<(u32, u32)>) {
    let (width, height) = out;
    let fits = |&(w, h): &(u32, u32)| w + inset <= width && h + inset <= height;
    let (perf, top) = (perf.filter(fits), top.filter(fits));
    let top_at = top.map(|_| (inset, inset));
    let Some(perf) = perf else { return (None, top_at) };
    let Some(top) = top.filter(|_| corner == PerfCorner::TopLeft) else {
        return (Some(corner.at(out, inset, perf)), top_at);
    };
    let below = inset + perf.1 + inset;
    if below + top.1 + inset <= height {
        return (Some((inset, inset)), Some((inset, below)));
    }
    let covers = |(x, y): (u32, u32)| x < inset + top.0 && inset < x + perf.0 && y < inset + top.1 && inset < y + perf.1;
    let perf_at = [PerfCorner::BottomLeft, PerfCorner::TopRight, PerfCorner::BottomRight]
        .into_iter()
        .map(|c| c.at(out, inset, perf))
        .find(|&at| !covers(at))
        .unwrap_or_else(|| PerfCorner::BottomLeft.at(out, inset, perf));
    (Some(perf_at), top_at)
}

/// The size of the performance panel drawn last, `width << 32 | height`
/// (0: none), for placing the progress panel below it on a present where
/// the panel's new drawing is not there yet.
static PERF_DRAWN: AtomicU64 = AtomicU64::new(0);

/// Whether a panel is to be drawn.
pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

/// A cell of the grid before scaling: the smoothed glyph (10 x 18) and a
/// pixel of space on either side and below it.
const CELL_W: u32 = 12;
const GLYPH_H: u32 = 18;
/// Rows' heights before scaling, and the panel's margin.
const ROW_H: u32 = 26;
const TITLE_H: u32 = 34;
const RULE_H: u32 = 12;
const MARGIN: u32 = 20;

/// How a panel is drawn: the scale of its pixels, and its spacing before
/// scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    /// Pixels of the picture for one before scaling; need not be whole.
    scale: f32,
    /// Around the rows, and between the panel's sides and its text.
    margin: u32,
    /// A plain row's height.
    row: u32,
    /// A line around the panel.
    border: bool,
}

impl Look {
    /// The settings menu's, at a whole scale.
    fn menu(scale: u32) -> Look {
        Look { scale: scale as f32, margin: MARGIN, row: ROW_H, border: true }
    }

    /// The corner and top banner panels: closer set, with a crisp launcher card border.
    fn corner(scale: f32) -> Look {
        Look { scale, margin: 12, row: 22, border: true }
    }

    /// A length before scaling, in the picture's pixels.
    fn px(&self, v: u32) -> u32 {
        (v as f32 * self.scale).round() as u32
    }
}

/// Theme palette for all in-game overlays (F9 performance HUD, F10 settings
/// menu, and pipeline compilation banner). Mirrors the launcher's CSS design
/// tokens (`launcher/src/theme.css`), defaulting to **Beer** (black and
/// pastel red) and overridable via `BEER_OVERLAY_THEME`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverlayPalette {
    bg: [u8; 3],
    bg_elevated: [u8; 3],
    surface: [u8; 3],
    surface_hover: [u8; 3],
    border: [u8; 3],
    border_strong: [u8; 3],
    fg: [u8; 3],
    fg_muted: [u8; 3],
    fg_subtle: [u8; 3],
    accent: [u8; 3],
    ok: [u8; 3],
    warn: [u8; 3],
    danger: [u8; 3],
}

fn blend(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round().clamp(0.0, 255.0) as u8)
}

fn parse_hex_rgb(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

impl OverlayPalette {
    /// Beer's own: black panels, pastel red headings and selection, soft
    /// greys for text. The default.
    const BEER: Self = Self {
        bg: [0x0a, 0x0a, 0x0b],
        bg_elevated: [0x13, 0x12, 0x14],
        surface: [0x1b, 0x19, 0x1b],
        surface_hover: [0x26, 0x22, 0x24],
        border: [0x2c, 0x27, 0x29],
        border_strong: [0x4a, 0x3f, 0x43],
        fg: [0xf6, 0xee, 0xf0],
        fg_muted: [0xb3, 0xa5, 0xa9],
        fg_subtle: [0x7a, 0x6c, 0x70],
        accent: [0xf2, 0x8c, 0x8c],
        ok: [0x8f, 0xd6, 0xa8],
        warn: [0xf2, 0xc4, 0x8d],
        danger: [0xff, 0x6b, 0x6b],
    };

    const EMBER: Self = Self {
        bg: [0x0c, 0x0b, 0x0a],
        bg_elevated: [0x14, 0x12, 0x10],
        surface: [0x1c, 0x19, 0x17],
        surface_hover: [0x26, 0x22, 0x1f],
        border: [0x2a, 0x25, 0x22],
        border_strong: [0x43, 0x3b, 0x35],
        fg: [0xf5, 0xf2, 0xee],
        fg_muted: [0xa8, 0x9f, 0x96],
        fg_subtle: [0x73, 0x6a, 0x62],
        accent: [0xf9, 0x73, 0x16],
        ok: [0x4a, 0xde, 0x80],
        warn: [0xfb, 0xbf, 0x24],
        danger: [0xf8, 0x71, 0x71],
    };

    const OBSIDIAN: Self = Self {
        bg: [0x0c, 0x0c, 0x0c],
        bg_elevated: [0x12, 0x12, 0x12],
        surface: [0x18, 0x18, 0x18],
        surface_hover: [0x22, 0x22, 0x22],
        border: [0x26, 0x26, 0x26],
        border_strong: [0x3e, 0x3e, 0x3e],
        fg: [0xf2, 0xf2, 0xf2],
        fg_muted: [0xa3, 0xa3, 0xa3],
        fg_subtle: [0x6e, 0x6e, 0x6e],
        accent: [0xf5, 0xf5, 0xf5],
        ok: [0x7f, 0xa6, 0x8a],
        warn: [0xbf, 0xa0, 0x6c],
        danger: [0xbf, 0x75, 0x75],
    };

    const PAPER: Self = Self {
        bg: [0xf7, 0xf6, 0xf3],
        bg_elevated: [0xfd, 0xfd, 0xfc],
        surface: [0xef, 0xed, 0xe8],
        surface_hover: [0xe5, 0xe2, 0xdb],
        border: [0xde, 0xdb, 0xd4],
        border_strong: [0xb5, 0xb0, 0xa6],
        fg: [0x14, 0x14, 0x13],
        fg_muted: [0x52, 0x50, 0x4c],
        fg_subtle: [0x82, 0x7f, 0x78],
        accent: [0x14, 0x14, 0x13],
        ok: [0x3f, 0x6b, 0x4b],
        warn: [0x8f, 0x6c, 0x2e],
        danger: [0x94, 0x3d, 0x3d],
    };

    const ZINC: Self = Self {
        bg: [0x18, 0x18, 0x1b],
        bg_elevated: [0x1f, 0x1f, 0x23],
        surface: [0x27, 0x27, 0x2c],
        surface_hover: [0x31, 0x31, 0x38],
        border: [0x32, 0x32, 0x3a],
        border_strong: [0x4d, 0x4d, 0x59],
        fg: [0xf4, 0xf4, 0xf6],
        fg_muted: [0xa1, 0xa1, 0xaa],
        fg_subtle: [0x71, 0x71, 0x7a],
        accent: [0xf4, 0xf4, 0xf6],
        ok: [0x7e, 0xa6, 0x8d],
        warn: [0xc2, 0xa4, 0x6e],
        danger: [0xc2, 0x78, 0x7c],
    };

    const CHALK: Self = Self {
        bg: [0xe6, 0xe6, 0xe4],
        bg_elevated: [0xf0, 0xf0, 0xee],
        surface: [0xdc, 0xdc, 0xd9],
        surface_hover: [0xd0, 0xd0, 0xcc],
        border: [0xc4, 0xc4, 0xc0],
        border_strong: [0x92, 0x92, 0x8d],
        fg: [0x17, 0x17, 0x17],
        fg_muted: [0x4a, 0x4a, 0x48],
        fg_subtle: [0x72, 0x72, 0x6f],
        accent: [0x1a, 0x1a, 0x1a],
        ok: [0x38, 0x61, 0x44],
        warn: [0x87, 0x64, 0x28],
        danger: [0x8c, 0x38, 0x38],
    };

    const INK: Self = Self {
        bg: [0x00, 0x00, 0x00],
        bg_elevated: [0x08, 0x08, 0x08],
        surface: [0x11, 0x11, 0x11],
        surface_hover: [0x1d, 0x1d, 0x1d],
        border: [0x2c, 0x2c, 0x2c],
        border_strong: [0x68, 0x68, 0x68],
        fg: [0xff, 0xff, 0xff],
        fg_muted: [0xc2, 0xc2, 0xc2],
        fg_subtle: [0x80, 0x80, 0x80],
        accent: [0xff, 0xff, 0xff],
        ok: [0xff, 0xff, 0xff],
        warn: [0xb8, 0xb8, 0xb8],
        danger: [0xff, 0xff, 0xff],
    };

    fn from_preset(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "beer" => Some(Self::BEER),
            "ember" => Some(Self::EMBER),
            "obsidian" => Some(Self::OBSIDIAN),
            "paper" => Some(Self::PAPER),
            "zinc" => Some(Self::ZINC),
            "chalk" => Some(Self::CHALK),
            "ink" => Some(Self::INK),
            _ => None,
        }
    }

    fn parse(spec: &str) -> Self {
        let mut p = Self::BEER;
        for part in spec.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((key, val)) = part.split_once('=') {
                if key.eq_ignore_ascii_case("preset") {
                    if let Some(preset) = Self::from_preset(val) {
                        p = preset;
                    }
                    continue;
                }
                let Some(rgb) = parse_hex_rgb(val) else { continue };
                match key.trim().to_ascii_lowercase().as_str() {
                    "bg" => p.bg = rgb,
                    "bg-elevated" => p.bg_elevated = rgb,
                    "surface" => p.surface = rgb,
                    "surface-hover" => p.surface_hover = rgb,
                    "border" => p.border = rgb,
                    "border-strong" => p.border_strong = rgb,
                    "fg" => p.fg = rgb,
                    "fg-muted" => p.fg_muted = rgb,
                    "fg-subtle" => p.fg_subtle = rgb,
                    "accent" => p.accent = rgb,
                    "ok" => p.ok = rgb,
                    "warn" => p.warn = rgb,
                    "danger" => p.danger = rgb,
                    _ => {}
                }
            } else if let Some(preset) = Self::from_preset(part) {
                p = preset;
            }
        }
        p
    }

    fn selected_band(&self) -> [u8; 3] {
        blend(self.surface, self.accent, 0.20)
    }

    fn text(&self) -> [u8; 3] {
        blend(self.fg, self.fg_muted, 0.12)
    }
}

fn palette() -> &'static OverlayPalette {
    static PALETTE: OnceLock<OverlayPalette> = OnceLock::new();
    PALETTE.get_or_init(|| {
        std::env::var("BEER_OVERLAY_THEME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| OverlayPalette::parse(&s))
            .unwrap_or(OverlayPalette::BEER)
    })
}

pub(crate) fn accent_rgb() -> [u8; 3] {
    palette().accent
}

pub(crate) fn ok_rgb() -> [u8; 3] {
    palette().ok
}

pub(crate) fn free_rgb() -> [u8; 3] {
    palette().border_strong
}

pub(crate) fn other_rgb() -> [u8; 3] {
    palette().fg_subtle
}

pub(crate) fn unnamed_rgb() -> [u8; 3] {
    palette().surface_hover
}

fn tone(t: Tone) -> [u8; 3] {
    let p = palette();
    match t {
        Tone::Heading => p.fg,
        Tone::Text => p.text(),
        Tone::Dim => p.fg_muted,
        Tone::Value => p.accent,
        Tone::Fixed => p.warn,
        Tone::Now => p.ok,
        Tone::Later => p.warn,
        Tone::Rgb(colour) => colour,
    }
}

fn row_height(band: &Band, look: &Look) -> u32 {
    match band {
        Band::Title => TITLE_H,
        Band::Rule => RULE_H,
        Band::Bars(_) | Band::Head => 2 * look.row,
        Band::Meter { thick, .. } => u32::from(*thick) + 3,
        Band::Plain | Band::Selected => look.row,
    }
}

/// Where the first row starts before scaling: a title row against the
/// border, any other a margin below it.
fn top(panel: &Panel, look: &Look) -> u32 {
    if panel.rows.first().is_some_and(|r| r.band == Band::Title) { 1 } else { look.margin }
}

/// The panel's size in pixels before scaling.
fn size(panel: &Panel, look: &Look) -> (u32, u32) {
    let width = 2 * look.margin + u32::from(panel.columns) * CELL_W;
    let height = top(panel, look) + look.margin + panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>();
    (width, height)
}

/// The largest whole scale at which the menu's panel fits the output, from
/// one for each 1080 rows of it; 0 if it does not fit at 1.
fn scale(panel: &Panel, width: u32, height: u32) -> u32 {
    let (w, h) = size(panel, &Look::menu(1));
    let mut s = (height / 1080).max(1);
    while s > 0 && (w * s > width || h * s > height) {
        s -= 1;
    }
    s
}

/// A panel drawn: `width` x `height` pixels, RGB, rows top to bottom.
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 3]>,
}

/// Draws `panel` as `look` has it. An edge is its place before scaling
/// times the look's scale, rounded to a pixel. A glyph's pixels are laid
/// over the picture by how much of each of the picture's they cover, so
/// text keeps its shape at a scale that is not whole; at a whole scale
/// every pixel is covered wholly or not at all.
fn raster(panel: &Panel, look: Look) -> Picture {
    let p = palette();
    let (w, h) = size(panel, &look);
    let px = |v: u32| look.px(v);
    let (width, height) = (px(w).max(1), px(h).max(1));
    let one = px(1).max(1);
    let mut pixels = vec![p.bg; (width * height) as usize];
    let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32, colour: [u8; 3]| {
        let (x0, x1) = (x0.min(width), x1.min(width));
        for y in y0..y1.min(height) {
            let row = (y * width) as usize;
            if x0 < x1 {
                pixels[row + x0 as usize..row + x1 as usize].fill(colour);
            }
        }
    };
    if look.border {
        fill(0, 0, width, one, p.border_strong);
        fill(0, height - one, width, height, p.border_strong);
        fill(0, 0, one, height, p.border_strong);
        fill(width - one, 0, width, height, p.border_strong);
    }
    let mut y = top(panel, &look);
    // Text, drawn once the bands are down: column, top before scaling, the
    // glyphs' size (1, or 2 for a head row's first span), text, colour.
    let mut texts: Vec<(u32, u32, u32, &str, [u8; 3])> = Vec::new();
    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let (y0, y1) = (px(y), px(y + rh));
        match &row.band {
            Band::Title => {
                // Elevated, with Beer's accent along its left edge and its foot.
                fill(one, y0, width - one, y1, p.bg_elevated);
                fill(one, y0, one + px(4).max(1), y1, p.accent);
                fill(one, y1.saturating_sub(px(2).max(1)), width - one, y1, blend(p.border, p.accent, 0.55));
            }
            Band::Selected => {
                let left = px(look.margin / 2);
                let right = width.saturating_sub(left);
                fill(left, y0, right, y1, p.selected_band());
                fill(left, y0, left + px(3).max(1), y1, p.accent);
            }
            Band::Rule => {
                let line = px(y + rh / 2);
                fill(px(look.margin), line, width - px(look.margin), line + one, p.border);
            }
            Band::Bars(bars) => {
                // A baseline, and the bars standing on it in slots of three
                // (two of bar, one of gap) before scaling.
                let (left, right) = (look.margin, w - look.margin);
                let base = y + rh - 1;
                fill(px(left), px(base), px(right), y1, p.border);
                let shown = bars.len().min(((right - left) / 3) as usize);
                let mut x = right - shown as u32 * 3;
                for &(tall, tone_of) in &bars[bars.len() - shown..] {
                    let bar = (u32::from(tall) * (rh - 2) / 255).max(u32::from(tall > 0));
                    fill(px(x), px(base - bar), px(x + 2), px(base), tone(tone_of));
                    x += 3;
                }
                y += rh;
                continue;
            }
            Band::Meter { parts, mark, thick } => {
                let (left, right) = (px(look.margin), px(w - look.margin));
                let (top, bottom) = (px(y + 1), px(y + 1 + u32::from(*thick)));
                let bottom = bottom.max(top + 1);
                fill(left, top, right, bottom, p.surface);
                let along = |at: u64| left + (at * u64::from(right - left) / u64::from(u16::MAX)) as u32;
                let mut at = 0u64;
                for &(len, colour) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    fill(along(at), top, along(next), bottom, colour);
                    at = next;
                }
                if let Some(mark) = mark {
                    let x = along(u64::from(*mark)).min(right - one);
                    fill(x, y0, x + one, y1, p.fg);
                }
                y += rh;
                continue;
            }
            Band::Plain | Band::Head => {}
        }
        // Glyphs sit in the middle of their row. In a head row the first
        // span's are twice the size and the others stand on its baseline (a
        // glyph's is 14 of its 18 rows down).
        let head = row.band == Band::Head;
        let first = y + rh.saturating_sub(GLYPH_H * if head { 2 } else { 1 }) / 2;
        for (n, span) in row.spans.iter().enumerate() {
            let (big, at) = match (head, n) {
                (true, 0) => (2, first),
                (true, _) => (1, first + 14),
                (false, _) => (1, first),
            };
            texts.push((u32::from(span.column), at, big, span.text.as_str(), tone(span.tone)));
        }
        y += rh;
    }
    if look.border {
        let stripe = px(2).max(1);
        fill(one, one, width.saturating_sub(one), (one + stripe).min(height), p.accent);
    }
    for (column, top, big, text, colour) in texts {
        for (i, c) in text.chars().enumerate() {
            let column = column + i as u32 * big;
            if column + big > u32::from(panel.columns) {
                break;
            }
            if c == ' ' {
                continue;
            }
            let glyph = font::glyph(c);
            let left = look.margin + column * CELL_W + big;
            // The picture's pixels for one of the glyph's.
            let k = look.scale * big as f32;
            let (x0, y0) = (px(left), px(top));
            let x1 = px(left + glyph[0].len() as u32 * big).min(width);
            let y1 = px(top + GLYPH_H * big).min(height);
            for y in y0..y1 {
                let (v0, v1) = ((y - y0) as f32 / k, (y + 1 - y0) as f32 / k);
                for x in x0..x1 {
                    let (u0, u1) = ((x - x0) as f32 / k, (x + 1 - x0) as f32 / k);
                    let mut cover = 0.0f32;
                    for gy in (v0 as usize)..glyph.len().min(v1.ceil() as usize) {
                        let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                        for gx in (u0 as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                            if glyph[gy][gx] {
                                cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                            }
                        }
                    }
                    let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        let at = (y * width + x) as usize;
                        let under = pixels[at];
                        pixels[at] = std::array::from_fn(|n| {
                            (f32::from(under[n]) + (f32::from(colour[n]) - f32::from(under[n])) * cover).round() as u8
                        });
                    }
                }
            }
        }
    }
    Picture {
        width,
        height,
        pixels,
    }
}

/// How a back buffer's texel is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Texel {
    Rgba8,
    Bgra8,
    Rgb10a2,
    /// Four half floats; the colours are made linear.
    Rgba16f,
}

impl Texel {
    pub(crate) fn bytes(self) -> usize {
        if self == Texel::Rgba16f { 8 } else { 4 }
    }
}

/// An f32 in [0, 1] as an IEEE half (normal values and zero only).
fn half(v: f32) -> u16 {
    if v <= 0.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 {
        return 0;
    }
    ((exp as u16) << 10) | ((bits >> 13) & 0x3FF) as u16
}

/// Writes `picture` into `to`, rows `pitch` bytes apart, as `texel`s.
/// The colours are display values: stored as they are in the eight- and
/// ten-bit formats (which the title's frame fills with display values),
/// made linear for the float one.
///
/// # Safety
/// `to` must be writable for `pitch * picture.height` bytes, and `pitch`
/// at least `picture.width * texel.bytes()`.
pub(crate) unsafe fn encode(picture: &Picture, texel: Texel, to: *mut u8, pitch: usize) {
    let pq = (texel == Texel::Rgb10a2 && crate::hdr::hdr_active()).then(crate::hdr::paper_white);
    let mut pq_cache: std::collections::HashMap<[u8; 3], u32> = std::collections::HashMap::new();
    let linear = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    for y in 0..picture.height as usize {
        let row = &picture.pixels[y * picture.width as usize..(y + 1) * picture.width as usize];
        // SAFETY: inside the caller's rows.
        let out = unsafe { to.add(y * pitch) };
        for (x, &[r, g, b]) in row.iter().enumerate() {
            // SAFETY: as above; `x` is below the width.
            unsafe {
                match texel {
                    Texel::Rgba8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([r, g, b, 255]),
                    Texel::Bgra8 => out
                        .add(4 * x)
                        .cast::<[u8; 4]>()
                        .write_unaligned([b, g, r, 255]),
                    Texel::Rgb10a2 => {
                        let ten = |v: u8| u32::from(v) * 1023 / 255;
                        let v = match pq {
                            Some(white) => *pq_cache
                                .entry([r, g, b])
                                .or_insert_with(|| crate::hdr::pq_word([r, g, b], white)),
                            None => ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30,
                        };
                        out.add(4 * x).cast::<u32>().write_unaligned(v);
                    }
                    Texel::Rgba16f => {
                        let v = [half(linear(r)), half(linear(g)), half(linear(b)), half(1.0)];
                        out.add(8 * x).cast::<[u16; 4]>().write_unaligned(v);
                    }
                }
            }
        }
    }
}

/// The panel to draw at `place`: its number, its picture and the look it
/// was drawn with (`look_of` gives it, or none if the panel does not fit),
/// unless it is the one numbered `drawn`. Drawn outside the place's lock,
/// which [`show`] takes.
fn picture(place: Place, drawn: u64, look_of: impl FnOnce(&Panel) -> Option<Look>) -> Option<(u64, Picture, Look)> {
    let (number, panel) = {
        let panel = SLOTS[place as usize].panel.lock().unwrap_or_else(|e| e.into_inner());
        let (number, panel) = panel.as_ref()?;
        if *number == drawn {
            return None;
        }
        (*number, panel.clone())
    };
    let look = look_of(&panel)?;
    Some((number, raster(&panel, look), look))
}

pub(crate) use copy::record;
use copy::{CornerOutput, Prepared, prepare_corner};

/// The copy of the drawn panel into the back buffer (D3D12).
mod copy {
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{
        Look, PERF_DRAWN, PLACES, Panel, PerfCorner, Picture, Place, SLOTS, Texel, encode, panel_places, perf, picture,
        raster, scale, size,
    };

    /// A place's drawn panel: an upload buffer laid out as a texture of the
    /// back buffer's format, for one output, and the number of the panel in
    /// it. A changed panel is drawn into a new buffer; the one before lives
    /// on with the lists that copy from it.
    struct Drawn {
        /// Width, height, format and, for the corner's panel, its size.
        output: (u32, u32, i32, u32),
        panel: Option<Prepared>,
        number: u64,
    }

    /// Width, height and format of the output, and the panel's size
    /// ([`super::panel_scale`]): a change of any of them draws it again.
    pub(super) type CornerOutput = (u32, u32, DXGI_FORMAT, u32);

    #[derive(Clone)]
    pub(super) struct Prepared {
        buffer: ID3D12Resource,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        inset: u32,
    }

    /// Between the corner's panel and the output's edges, before scaling.
    const CORNER_INSET: u32 = 16;

    /// The scale the corner's panel is drawn at: the monitor's scale for
    /// text (its DPI over 96) times how much the picture is stretched into
    /// the window, so that the panel is as large on the screen as the
    /// system's setting asks of text. At 96 DPI it is 3/4: the font's lines
    /// are 18 pixels, a little above the system's own text. In eighths, so
    /// that the panel's edges fall the same from one drawing to the next;
    /// at a size other than 100% ([`super::panel_scale`]) in sixteenths,
    /// which give exact 75% and 125% steps at 96 DPI.
    fn corner_scale(back_height: u32, percent: u32) -> f32 {
        let (dpi, client_height) = crate::host::shown_dpi().unwrap_or((96, back_height));
        scale_for(dpi, client_height, back_height, percent)
    }

    fn scale_for(dpi: u32, client_height: u32, back_height: u32, percent: u32) -> f32 {
        const AT_96_DPI: f32 = 0.75;
        let stretch = if client_height > 0 { back_height as f32 / client_height as f32 } else { 1.0 };
        let asked = percent as f32 / 100.0;
        let steps = if percent == 100 { 8.0 } else { 16.0 };
        ((dpi as f32 / 96.0 * AT_96_DPI * stretch * asked * steps).round() / steps).clamp(0.5, 4.0)
    }

    #[cfg(test)]
    #[test]
    fn panel_size_keeps_100_percent_as_before_and_steps_in_sixteenths() {
        // 100% is the old eighths, unchanged.
        assert_eq!(scale_for(96, 1080, 1080, 100), 0.75);
        assert_eq!(scale_for(120, 1080, 1080, 100), 1.0);
        for (percent, expected) in [(75, 0.5625), (125, 0.9375), (150, 1.125), (200, 1.5)] {
            assert_eq!(scale_for(96, 1080, 1080, percent), expected);
        }
        assert_eq!(scale_for(144, 2160, 2160, 200), 2.25);
        assert_eq!(scale_for(144, 2160, 1080, 200), 1.125);
        assert_eq!(scale_for(96, 2160, 720, 75), 0.5);
        assert_eq!(scale_for(96, 0, 720, 100), 0.75);
        assert_eq!(percent_of(Place::Top), 100);
        assert_eq!(percent_of(Place::Middle), 100);
    }

    /// The size a place's panel is drawn at: the chosen one for the
    /// performance panel, 100% for the others.
    fn percent_of(place: Place) -> u32 {
        if place == Place::Corner { super::panel_scale() } else { 100 }
    }

    static DRAWN: [Mutex<Option<Drawn>>; 3] = [const { Mutex::new(None) }; 3];

    fn texel(format: DXGI_FORMAT) -> Option<Texel> {
        Some(match format {
            DXGI_FORMAT_R8G8B8A8_UNORM => Texel::Rgba8,
            DXGI_FORMAT_B8G8R8A8_UNORM => Texel::Bgra8,
            DXGI_FORMAT_R10G10B10A2_UNORM => Texel::Rgb10a2,
            DXGI_FORMAT_R16G16B16A16_FLOAT => Texel::Rgba16f,
            _ => return None,
        })
    }

    /// The corner look at `percent`, shrunk in 25% steps (not below 75%)
    /// until the panel fits the output: a large size never hides it.
    fn corner_look(panel: &Panel, width: u32, height: u32, percent: u32) -> Option<Look> {
        let mut percent = percent;
        loop {
            let look = Look::corner(corner_scale(height, percent));
            let (w, h) = size(panel, &look);
            if look.px(w + 2 * CORNER_INSET) <= width && look.px(h + 2 * CORNER_INSET) <= height {
                return Some(look);
            }
            if percent <= 75 {
                return None;
            }
            percent = percent.saturating_sub(25).max(75);
        }
    }

    fn prepare(
        host: &crate::host::Host,
        picture: &Picture,
        format: DXGI_FORMAT,
        texel: Texel,
        inset: u32,
    ) -> Option<Prepared> {
        let pitch = (u64::from(picture.width) * texel.bytes() as u64)
            .next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(picture.height))?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: format,
                Width: picture.width,
                Height: picture.height,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        // SAFETY: the new mapped buffer holds pitch bytes for each row.
        unsafe { encode(picture, texel, data, pitch as usize) };
        Some(Prepared { buffer, footprint, inset })
    }

    pub(super) fn prepare_corner(panel: &Panel, (width, height, format, percent): CornerOutput) -> Option<Prepared> {
        let host = crate::host::host()?;
        let look = corner_look(panel, width, height, percent)?;
        let picture = raster(panel, look);
        prepare(host, &picture, format, texel(format)?, look.px(CORNER_INSET))
    }

    /// Records into `list` the copies of the panels shown into `back` (in
    /// the copy-destination state, `width` x `height` of `format`), drawing
    /// a panel first if it changed. Returns the buffers copied from, which
    /// the caller keeps until the list has run; `None` if nothing was
    /// recorded.
    pub(crate) fn record(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
    ) -> Option<Vec<ID3D12Resource>> {
        use std::sync::atomic::Ordering;
        let texel = texel(format)?;
        let shows = |place: Place| SLOTS[place as usize].shown.load(Ordering::Acquire);
        let prepared: Vec<(Place, Prepared)> = PLACES
            .iter()
            .filter(|&&place| shows(place))
            .filter_map(|&place| Some((place, prepare_one(host, format, texel, width, height, place)?)))
            .collect();
        let size = |p: &Prepared| (p.footprint.Footprint.Width, p.footprint.Footprint.Height);
        let of = |place: Place| prepared.iter().find(|(p, _)| *p == place).map(|(_, panel)| panel);
        // The performance panel's size as drawn now, else as drawn last
        // while it still shows.
        let perf = match of(Place::Corner).map(size) {
            Some((w, h)) => {
                PERF_DRAWN.store(u64::from(w) << 32 | u64::from(h), Ordering::Relaxed);
                Some((w, h))
            }
            None if shows(Place::Corner) => match PERF_DRAWN.load(Ordering::Relaxed) {
                0 => None,
                drawn => Some(((drawn >> 32) as u32, drawn as u32)),
            },
            None => {
                PERF_DRAWN.store(0, Ordering::Relaxed);
                None
            }
        };
        let inset = of(Place::Corner).or(of(Place::Top)).map_or(0, |p| p.inset);
        let (perf_at, top_at) =
            panel_places(PerfCorner::chosen(), (width, height), inset, perf, of(Place::Top).map(size));
        let buffers: Vec<ID3D12Resource> = prepared
            .iter()
            .filter_map(|(place, panel)| {
                let at = match place {
                    Place::Middle => {
                        let (w, h) = size(panel);
                        (w <= width && h <= height).then(|| ((width - w) / 2, (height - h) / 2))
                    }
                    Place::Corner => perf_at,
                    Place::Top => top_at,
                };
                record_prepared(list, back, at?, panel)
            })
            .collect();
        (!buffers.is_empty()).then_some(buffers)
    }

    /// The drawn panel of `place` for this output, drawn again first if it
    /// changed; `None` if there is none to copy.
    fn prepare_one(
        host: &crate::host::Host,
        format: DXGI_FORMAT,
        texel: Texel,
        width: u32,
        height: u32,
        place: Place,
    ) -> Option<Prepared> {
        let percent = percent_of(place);
        if place == Place::Corner && perf::off_present() {
            return perf::drawn((width, height, format, percent));
        }
        let mut drawn = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner());
        let output = (width, height, format.0, percent);
        if drawn.as_ref().is_some_and(|d| d.output != output) {
            *drawn = None;
        }
        let d = drawn.get_or_insert_with(|| Drawn { output, panel: None, number: 0 });
        let look_of = |panel: &Panel| match place {
            Place::Middle => {
                let s = scale(panel, width, height);
                (s > 0).then(|| Look::menu(s))
            }
            Place::Corner | Place::Top => corner_look(panel, width, height, percent),
        };
        if let Some((number, picture, look)) = picture(place, d.number, look_of) {
            let inset = if place == Place::Middle { 0 } else { look.px(CORNER_INSET) };
            d.panel = Some(prepare(host, &picture, format, texel, inset)?);
            d.number = number;
        }
        d.panel.clone()
    }

    /// Copies `panel` into `back` with its top left at `(x, y)`.
    fn record_prepared(
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        (x, y): (u32, u32),
        panel: &Prepared,
    ) -> Option<ID3D12Resource> {
        let Prepared { buffer, footprint, .. } = panel;
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(back) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list; the back buffer is a copy destination and
        // holds the footprint at (x, y); the caller keeps the buffer until
        // the list has run.
        unsafe { list.CopyTextureRegion(&to, x, y, 0, &from, None) };
        Some(buffer.clone())
    }
}

#[cfg(test)]
mod corner_tests {
    use super::{PerfCorner, panel_places};

    const OUT: (u32, u32) = (1920, 1080);
    const PERF: (u32, u32) = (300, 200);
    const TOP: (u32, u32) = (400, 100);

    #[test]
    fn the_corner_is_top_left_unless_asked_for_another() {
        assert_eq!(PerfCorner::parse(None), PerfCorner::TopLeft);
        assert_eq!(PerfCorner::parse(Some("")), PerfCorner::TopLeft);
        assert_eq!(PerfCorner::parse(Some("middle")), PerfCorner::TopLeft);
        assert_eq!(PerfCorner::parse(Some("top-left")), PerfCorner::TopLeft);
        assert_eq!(PerfCorner::parse(Some(" Top-Right ")), PerfCorner::TopRight);
        assert_eq!(PerfCorner::parse(Some("bottom_left")), PerfCorner::BottomLeft);
        assert_eq!(PerfCorner::parse(Some("BOTTOM-RIGHT")), PerfCorner::BottomRight);
    }

    #[test]
    fn each_corner_keeps_the_inset_from_its_edges() {
        let at = |corner| panel_places(corner, OUT, 16, Some(PERF), None).0;
        assert_eq!(at(PerfCorner::TopLeft), Some((16, 16)));
        assert_eq!(at(PerfCorner::TopRight), Some((1920 - 300 - 16, 16)));
        assert_eq!(at(PerfCorner::BottomLeft), Some((16, 1080 - 200 - 16)));
        assert_eq!(at(PerfCorner::BottomRight), Some((1920 - 300 - 16, 1080 - 200 - 16)));
        // The progress panel alone: top left.
        assert_eq!(panel_places(PerfCorner::TopLeft, OUT, 16, None, Some(TOP)), (None, Some((16, 16))));
    }

    #[test]
    fn the_progress_panel_goes_below_a_top_left_performance_panel() {
        let both = panel_places(PerfCorner::TopLeft, OUT, 16, Some(PERF), Some(TOP));
        assert_eq!(both, (Some((16, 16)), Some((16, 16 + 200 + 16))));
        // In any other corner it stays at the top left.
        for corner in [PerfCorner::TopRight, PerfCorner::BottomLeft, PerfCorner::BottomRight] {
            let (perf, top) = panel_places(corner, OUT, 16, Some(PERF), Some(TOP));
            assert_eq!(top, Some((16, 16)));
            assert_eq!(perf, panel_places(corner, OUT, 16, Some(PERF), None).0);
        }
    }

    #[test]
    fn panels_that_do_not_fit_one_above_the_other_stay_on_screen() {
        // 16 + 200 + 16 + 100 + 16 = 348 does not fit in 300 lines.
        let out = (1000, 300);
        let (perf, top) = panel_places(PerfCorner::TopLeft, out, 16, Some(PERF), Some(TOP));
        assert_eq!(top, Some((16, 16)));
        // Bottom left would cover the progress panel: the top right.
        assert_eq!(perf, Some((1000 - 300 - 16, 16)));
        // Room at the bottom left: the next corner down.
        let (perf, top) = panel_places(PerfCorner::TopLeft, out, 16, Some(PERF), Some((400, 60)));
        assert_eq!(top, Some((16, 16)));
        assert_eq!(perf, Some((16, 300 - 200 - 16)));
        // Exactly fitting one above the other still stacks.
        let out = (1000, 16 + 200 + 16 + 100 + 16);
        assert_eq!(
            panel_places(PerfCorner::TopLeft, out, 16, Some(PERF), Some(TOP)),
            (Some((16, 16)), Some((16, 16 + 200 + 16)))
        );
        // Every place returned keeps the panel inside the output.
        for (w, h) in [(320, 240), (640, 360), (700, 260), (1000, 300), (330, 600)] {
            for corner in [PerfCorner::TopLeft, PerfCorner::TopRight, PerfCorner::BottomLeft, PerfCorner::BottomRight] {
                let (perf, top) = panel_places(corner, (w, h), 16, Some(PERF), Some(TOP));
                if let Some((x, y)) = perf {
                    assert!(x + PERF.0 <= w && y + PERF.1 <= h, "{corner:?} in {w}x{h}");
                }
                if let Some((x, y)) = top {
                    assert!(x + TOP.0 <= w && y + TOP.1 <= h, "{corner:?} in {w}x{h}");
                }
            }
        }
    }

    #[test]
    fn a_panel_too_large_for_the_output_is_not_placed() {
        assert_eq!(panel_places(PerfCorner::BottomRight, (200, 1080), 16, Some(PERF), None), (None, None));
        assert_eq!(panel_places(PerfCorner::TopLeft, (300, 1080), 16, Some(PERF), Some(TOP)), (None, None));
    }
}

#[cfg(test)]
mod theme_tests {
    use super::OverlayPalette;

    #[test]
    fn overlay_palette_parses_presets_and_token_overrides() {
        assert_eq!(OverlayPalette::parse("ember"), OverlayPalette::EMBER);
        assert_eq!(OverlayPalette::parse("paper"), OverlayPalette::PAPER);
        assert_eq!(OverlayPalette::parse("ink"), OverlayPalette::INK);
        assert_eq!(OverlayPalette::parse("beer"), OverlayPalette::BEER);
        assert_eq!(OverlayPalette::parse("unknown"), OverlayPalette::BEER);

        let custom = OverlayPalette::parse("obsidian;accent=#ff5500;bg=#101010;ok=#00ff88");
        assert_eq!(custom.bg, [0x10, 0x10, 0x10]);
        assert_eq!(custom.accent, [0xff, 0x55, 0x00]);
        assert_eq!(custom.ok, [0x00, 0xff, 0x88]);
        assert_eq!(custom.fg, OverlayPalette::OBSIDIAN.fg);
    }
}
