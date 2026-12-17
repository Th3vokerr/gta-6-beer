//! What F9 shows while DLSS 5 runs: the card's temperature and power draw
//! (with its power limit), and the processor's temperature, so a player can
//! see that the card is not run past what it takes.
//!
//! The card's figures come from the driver's management library
//! (`nvml.dll`, beside every NVIDIA driver in System32), read for the card
//! the game renders on (matched by its PCI ids). The processor's comes from
//! the hottest of the PC's thermal zones as Windows counts them (the
//! `Thermal Zone Information` performance counters, which need no driver
//! of ours); on some boards that zone is the board's and reads lower than
//! the cores, and a PC without one shows no figure.
//!
//! Read at most once a second, on the panel's worker; nothing is loaded or
//! asked for until DLSS 5 is on and the panel shown.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A temperature from which the card is taken to run hot: the figure the
/// warning shown when DLSS 5 is turned on names.
pub(crate) const HOT_GPU_C: u32 = 83;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Reading {
    /// The card's core temperature, in degrees C.
    pub gpu_c: Option<u32>,
    /// The card's power draw and its limit, in watts.
    pub gpu_w: Option<(f32, Option<f32>)>,
    /// The hottest thermal zone, in degrees C.
    pub cpu_c: Option<f32>,
}

/// The last reading, at most a second old.
pub(crate) fn reading() -> Reading {
    static LAST: Mutex<Option<(Instant, Reading)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, r)) = *last
        && at.elapsed() < Duration::from_secs(1)
    {
        return r;
    }
    let card = nvml::card();
    let r = Reading {
        gpu_c: card.and_then(nvml::Card::temperature),
        gpu_w: card.and_then(|c| c.power().map(|w| (w, c.power_limit()))),
        cpu_c: zones::hottest(),
    };
    *last = Some((Instant::now(), r));
    r
}

/// The rows' text: `("GPU temp", "71 C")`, `("GPU power", "182 / 220 W")`,
/// `("CPU temp", "64 C")`, and whether each is at or past its warning.
pub(crate) fn rows(r: Reading) -> [(&'static str, String, bool); 3] {
    let gpu_c = r.gpu_c.map_or_else(|| "-".to_owned(), |c| format!("{c} C"));
    let gpu_w = match r.gpu_w {
        Some((w, Some(limit))) => format!("{w:.0} / {limit:.0} W"),
        Some((w, None)) => format!("{w:.0} W"),
        None => "-".to_owned(),
    };
    let at_limit = matches!(r.gpu_w, Some((w, Some(limit))) if limit > 0.0 && w >= limit * 0.98);
    let cpu_c = r.cpu_c.map_or_else(|| "-".to_owned(), |c| format!("{c:.0} C"));
    [
        ("GPU temp", gpu_c, r.gpu_c.is_some_and(|c| c >= HOT_GPU_C)),
        ("GPU power", gpu_w, at_limit),
        ("CPU temp", cpu_c, r.cpu_c.is_some_and(|c| c >= 90.0)),
    ]
}

mod nvml {
    use super::OnceLock;
    use std::ffi::c_void;

    type Device = *mut c_void;
    type Init = unsafe extern "C" fn() -> i32;
    type Count = unsafe extern "C" fn(*mut u32) -> i32;
    type ByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
    type Pci = unsafe extern "C" fn(Device, *mut PciInfo) -> i32;
    type Temperature = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
    type Milliwatts = unsafe extern "C" fn(Device, *mut u32) -> i32;

    /// `nvmlPciInfo_t` (`nvml.h`), as `nvmlDeviceGetPciInfo_v3` fills it.
    #[repr(C)]
    struct PciInfo {
        bus_id_legacy: [u8; 16],
        domain: u32,
        bus: u32,
        device: u32,
        /// The device id in the high 16 bits, the vendor's in the low.
        pci_device_id: u32,
        pci_sub_system_id: u32,
        bus_id: [u8; 32],
    }

    #[derive(Clone, Copy)]
    pub(super) struct Card {
        device: Device,
        temperature: Temperature,
        power: Milliwatts,
        limit: Option<Milliwatts>,
    }

    // SAFETY: the handle is the library's, valid for the process's life, and
    // its queries may be made from any thread.
    unsafe impl Send for Card {}
    unsafe impl Sync for Card {}

    impl Card {
        pub(super) fn temperature(self) -> Option<u32> {
            let mut c = 0u32;
            // SAFETY: the library's handle and an out value of ours; sensor 0
            // is the core (`NVML_TEMPERATURE_GPU`).
            (unsafe { (self.temperature)(self.device, 0, &mut c) } == 0 && c > 0 && c < 150).then_some(c)
        }

        pub(super) fn power(self) -> Option<f32> {
            let mut mw = 0u32;
            // SAFETY: as above.
            (unsafe { (self.power)(self.device, &mut mw) } == 0 && mw > 0).then(|| mw as f32 / 1000.0)
        }

        pub(super) fn power_limit(self) -> Option<f32> {
            let mut mw = 0u32;
            let limit = self.limit?;
            // SAFETY: as above.
            (unsafe { limit(self.device, &mut mw) } == 0 && mw > 0).then(|| mw as f32 / 1000.0)
        }
    }

    /// The card the game renders on, once; `None` without the library or a
    /// card of its that matches.
    pub(super) fn card() -> Option<Card> {
        static CARD: OnceLock<Option<Card>> = OnceLock::new();
        *CARD.get_or_init(|| {
            let card = open();
            tracing::info!(found = card.is_some(), "F9: the card's temperature and power, for DLSS 5");
            card
        })
    }

    fn open() -> Option<Card> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
        let name: Vec<u16> = "nvml.dll".encode_utf16().chain([0]).collect();
        // SAFETY: a system library, looked for in System32 only.
        let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return None;
        }
        let find = |symbol: &[u8]| {
            // SAFETY: a NUL-terminated name in a loaded module.
            unsafe { GetProcAddress(module, symbol.as_ptr()) }
        };
        // SAFETY: each address is the named export, whose signature `nvml.h` gives.
        let (init, count, by_index, pci, temperature, power) = unsafe {
            (
                std::mem::transmute::<_, Init>(find(b"nvmlInit_v2\0")?),
                std::mem::transmute::<_, Count>(find(b"nvmlDeviceGetCount_v2\0")?),
                std::mem::transmute::<_, ByIndex>(find(b"nvmlDeviceGetHandleByIndex_v2\0")?),
                std::mem::transmute::<_, Pci>(find(b"nvmlDeviceGetPciInfo_v3\0")?),
                std::mem::transmute::<_, Temperature>(find(b"nvmlDeviceGetTemperature\0")?),
                std::mem::transmute::<_, Milliwatts>(find(b"nvmlDeviceGetPowerUsage\0")?),
            )
        };
        // SAFETY: as above.
        let limit = find(b"nvmlDeviceGetEnforcedPowerLimit\0").map(|f| unsafe { std::mem::transmute::<_, Milliwatts>(f) });
        // SAFETY: the library's own start; it may be called more than once.
        if unsafe { init() } != 0 {
            return None;
        }
        let mut n = 0u32;
        // SAFETY: an out value of ours.
        if unsafe { count(&mut n) } != 0 || n == 0 {
            return None;
        }
        let wanted = crate::host::host().and_then(|h| h.adapter_pci_ids());
        let mut first = None;
        for i in 0..n.min(16) {
            let mut device: Device = std::ptr::null_mut();
            // SAFETY: an index under the count, an out value of ours.
            if unsafe { by_index(i, &mut device) } != 0 || device.is_null() {
                continue;
            }
            let card = Card { device, temperature, power, limit };
            first.get_or_insert(card);
            // SAFETY: plain data the call fills.
            let mut info: PciInfo = unsafe { std::mem::zeroed() };
            if unsafe { pci(device, &mut info) } == 0 && wanted.is_some_and(|ids| matches(ids, info.pci_device_id)) {
                return Some(card);
            }
        }
        // One card, or the game's not told apart: the first.
        if n == 1 || wanted.is_none() { first } else { None }
    }

    /// Whether `pci_device_id` (device id high, vendor id low) is that of
    /// `(vendor, device)`.
    pub(super) fn matches((vendor, device): (u32, u32), pci_device_id: u32) -> bool {
        pci_device_id & 0xffff == vendor && pci_device_id >> 16 == device
    }
}

mod zones {
    use super::Mutex;
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW,
        PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };

    struct Query {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
        /// The counter is in tenths of a kelvin (else whole kelvins).
        tenths: bool,
    }

    // SAFETY: the handles are used under the mutex only, one thread at a time.
    unsafe impl Send for Query {}

    /// The hottest zone in degrees C, `None` when the PC counts none.
    pub(super) fn hottest() -> Option<f32> {
        static QUERY: Mutex<Option<Option<Query>>> = Mutex::new(None);
        let mut held = QUERY.lock().unwrap_or_else(|e| e.into_inner());
        let q = held.get_or_insert_with(open).as_ref()?;
        // SAFETY: our open query.
        if unsafe { PdhCollectQueryData(q.query) } != 0 {
            return None;
        }
        let mut size = 0u32;
        let mut items = 0u32;
        // SAFETY: a size query (no buffer).
        let first = unsafe { PdhGetFormattedCounterArrayW(q.counter, PDH_FMT_DOUBLE, &mut size, &mut items, std::ptr::null_mut()) };
        if first != PDH_MORE_DATA || size == 0 {
            return None;
        }
        let each = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let mut buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = Vec::with_capacity((size as usize).div_ceil(each));
        // SAFETY: a buffer of at least `size` bytes, as asked for.
        if unsafe { PdhGetFormattedCounterArrayW(q.counter, PDH_FMT_DOUBLE, &mut size, &mut items, buf.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: the call wrote `items` entries.
        unsafe { buf.set_len((items as usize).min(buf.capacity())) };
        buf.iter()
            .filter(|item| item.FmtValue.CStatus == 0)
            // SAFETY: asked for as doubles.
            .map(|item| unsafe { item.FmtValue.Anonymous.doubleValue })
            .filter_map(|k| celsius(k, q.tenths))
            .reduce(f32::max)
    }

    /// Degrees C of a zone's counter value; `None` for one no zone reads.
    pub(super) fn celsius(value: f64, tenths: bool) -> Option<f32> {
        let kelvin = if tenths { value / 10.0 } else { value };
        let c = (kelvin - 273.15) as f32;
        (c > 0.0 && c < 125.0).then_some(c)
    }

    fn open() -> Option<Query> {
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        // SAFETY: a live query of our own, its handle written to ours.
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        for (path, tenths) in [
            (r"\Thermal Zone Information(*)\High Precision Temperature", true),
            (r"\Thermal Zone Information(*)\Temperature", false),
        ] {
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: our query, a NUL-terminated path, an out handle of ours.
            if unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) } == 0 {
                tracing::info!(path, "F9: the processor's temperature, from the PC's thermal zones");
                return Some(Query { query, counter, tenths });
            }
        }
        tracing::info!("F9: the PC counts no thermal zone; no processor temperature");
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_matched_by_its_vendor_and_device() {
        assert!(nvml::matches((0x10de, 0x2783), 0x2783_10de));
        assert!(!nvml::matches((0x10de, 0x2783), 0x2782_10de));
        assert!(!nvml::matches((0x1002, 0x2783), 0x2783_10de));
    }

    #[test]
    fn zones_read_in_kelvins_or_tenths_of_them() {
        assert_eq!(zones::celsius(3232.0, true).map(f32::round), Some(50.0));
        assert_eq!(zones::celsius(323.15, false).map(f32::round), Some(50.0));
        assert_eq!(zones::celsius(0.0, false), None);
        assert_eq!(zones::celsius(500.0, false), None);
    }

    #[test]
    fn the_rows_fit_and_warn_at_their_marks() {
        let cool = Reading { gpu_c: Some(70), gpu_w: Some((180.4, Some(220.0))), cpu_c: Some(61.6) };
        let [t, w, c] = rows(cool);
        assert_eq!((t.1.as_str(), t.2), ("70 C", false));
        assert_eq!((w.1.as_str(), w.2), ("180 / 220 W", false));
        assert_eq!((c.1.as_str(), c.2), ("62 C", false));
        let hot = Reading { gpu_c: Some(HOT_GPU_C), gpu_w: Some((219.0, Some(220.0))), cpu_c: Some(95.0) };
        assert!(rows(hot).iter().all(|row| row.2));
        let none = rows(Reading::default());
        assert!(none.iter().all(|row| row.1 == "-" && !row.2));
        for (label, value, _) in rows(hot) {
            assert!(label.len() + value.len() < 28, "{label} {value}");
        }
    }
}
