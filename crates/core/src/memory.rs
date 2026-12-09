//! The App Manager's Memory card, with no platform code: how raw counters from the
//! system become the figures people see, what each one means, and the words around them.
//! The panel's `mac/apps/memory.rs` and `win/apps/memory.rs` only read the system (the
//! raw structures below) and draw the rows this module lays out.
//!
//! Every figure is one of these, and the card never shows a number it has guessed:
//! anything the system cannot give is `None` and reads "Not available".
//!
//! # macOS definitions (they follow Activity Monitor)
//!
//! Counts come from `host_statistics64` (`vm_statistics64`, in pages of `hw.pagesize`).
//!
//! - **Physical memory**: `hw.memsize`.
//! - **App memory** = internal (anonymous) pages minus purgeable ones.
//! - **Memory used** = app memory + wired + compressed. This is Activity Monitor's
//!   "Memory Used". It does not count cached files.
//! - **Cached files** = file-backed (external) pages + purgeable pages. macOS gives them
//!   back the moment something needs the room, so they are not "used".
//! - **Available** = physical memory minus memory used: free pages plus cached files
//!   (plus a few small kernel leftovers). What a new app could get without swapping.
//! - **Compressed** = `compressor_page_count`: RAM the compressor itself occupies. The
//!   data in it is larger (`total_uncompressed_pages_in_compressor`); the difference is
//!   RAM saved.
//! - **Pressure** = `kern.memorystatus_vm_pressure_level` (1 normal, 2 warning, 4
//!   critical), the level behind Activity Monitor's green, yellow and red graph. The
//!   bar beside it fills with `100 - kern.memorystatus_level` (that is the free
//!   percentage the kernel reports).
//! - **Swap** = `vm.swapusage`. The swap file grows and shrinks, so only the used amount
//!   is a real figure. The size of the file is not a limit.
//! - **Swap traffic** = swap-ins and swap-outs (pages moved between RAM and the swap
//!   file). Shown as a rate between two readings and as totals since start-up. Page-ins
//!   are not shown: most are plain file reads (opening an app), not a sign of trouble.
//!
//! # Windows definitions
//!
//! - **Physical memory**, **available**: `GlobalMemoryStatusEx`. In use = total minus
//!   available (compressed memory is inside it).
//! - **Compressed**: the working set of the "Memory Compression" process. Not available
//!   when Windows will not let a normal program read it.
//! - **Commit** (the "virtual memory" figure): memory promised to programs against the
//!   most Windows will promise (RAM plus page files).
//! - **Page file**: space in use in the page files, of the space they have.
//! - **Pressure** is an ESTIMATE: Windows has no pressure level. It is worked out from
//!   how little is available and how much of the commit limit is promised.

/// The system the figures come from. Words and units differ a little.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Mac,
    Windows,
}

/// How hard the computer is working to keep memory for everyone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}

impl Pressure {
    /// macOS: Activity Monitor's wording. Windows: "Normal", "Rising", "High".
    pub fn label(self, system: System) -> &'static str {
        match (system, self) {
            (_, Pressure::Normal) => "Normal",
            (System::Mac, Pressure::Warning) => "Warning",
            (System::Mac, Pressure::Critical) => "Critical",
            (System::Windows, Pressure::Warning) => "Rising",
            (System::Windows, Pressure::Critical) => "High",
        }
    }

    /// The reading `kern.memorystatus_vm_pressure_level` gives: 1, 2 or 4.
    pub fn from_level(level: u32) -> Option<Pressure> {
        match level {
            1 => Some(Pressure::Normal),
            2 => Some(Pressure::Warning),
            4 => Some(Pressure::Critical),
            _ => None,
        }
    }

    /// Used only if the level itself can't be read: from the kernel's free percentage
    /// (`kern.memorystatus_level`). An estimate; the real level is preferred.
    pub fn from_free_percent(percent: u32) -> Pressure {
        match percent {
            40.. => Pressure::Normal,
            15..40 => Pressure::Warning,
            _ => Pressure::Critical,
        }
    }
}

/// What `host_statistics64` says, in pages, plus the two sysctl pressure numbers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MacRaw {
    pub total: u64,
    pub page_size: u64,
    pub wired: u64,
    pub purgeable: u64,
    /// Anonymous pages: what apps allocated.
    pub internal: u64,
    /// Pages the compressor occupies, and the pages of data stored in it.
    pub compressor: u64,
    pub compressed_data: u64,
    pub swapins: u64,
    pub swapouts: u64,
    /// `vm.swapusage`, in bytes.
    pub swap_total: Option<u64>,
    pub swap_used: Option<u64>,
    /// `kern.memorystatus_vm_pressure_level` and `kern.memorystatus_level`.
    pub pressure_level: Option<u32>,
    pub free_percent: Option<u32>,
}

/// What the Windows memory calls say, in bytes. `None` when a call failed or the
/// system will not say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowsRaw {
    pub total: u64,
    pub available: u64,
    pub commit_used: Option<u64>,
    pub commit_limit: Option<u64>,
    pub page_file_used: Option<u64>,
    pub page_file_total: Option<u64>,
    pub compressed: Option<u64>,
}

/// Swap or page-file space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swap {
    pub used: u64,
    /// The size of the file(s). A real limit on Windows, only the current size on macOS.
    pub total: Option<u64>,
}

/// Swap traffic on a Mac.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Traffic {
    pub out_total: u64,
    pub in_total: u64,
    /// Bytes per second out of and into RAM since the last reading, if there was one.
    pub rate: Option<(f64, f64)>,
}

/// Everything the card shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Figures {
    pub system: System,
    pub total: u64,
    pub used: u64,
    pub available: u64,
    pub compressed: Option<u64>,
    /// How much more RAM the compressed data would take uncompressed.
    pub saved: Option<u64>,
    pub pressure: Option<Pressure>,
    /// 0 to 1, how full the pressure bar is.
    pub pressure_fill: f64,
    pub swap: Option<Swap>,
    /// Memory promised against what may be promised (Windows).
    pub commit: Option<(u64, u64)>,
    pub traffic: Option<Traffic>,
}

fn ratio(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { (part as f64 / whole as f64).clamp(0.0, 1.0) }
}

/// Figures for a Mac. `before` is the reading of the previous refresh and how many
/// seconds ago it was, for the swap rate.
pub fn mac_figures(raw: &MacRaw, before: Option<(&MacRaw, f64)>) -> Figures {
    let bytes = |pages: u64| pages.saturating_mul(raw.page_size);
    let compressed = bytes(raw.compressor);
    let app = raw.internal.saturating_sub(raw.purgeable);
    let used = bytes(app).saturating_add(bytes(raw.wired)).saturating_add(compressed).min(raw.total);
    let pressure =
        raw.pressure_level.and_then(Pressure::from_level).or_else(|| raw.free_percent.map(Pressure::from_free_percent));
    let pressure_fill = match (raw.free_percent, pressure) {
        (Some(free), _) => (100.0 - f64::from(free.min(100))) / 100.0,
        (None, Some(Pressure::Normal)) => 0.15,
        (None, Some(Pressure::Warning)) => 0.55,
        (None, Some(Pressure::Critical)) => 0.9,
        (None, None) => 0.0,
    };
    let rate = before.filter(|(_, seconds)| *seconds > 0.0).map(|(was, seconds)| {
        let per_second = |now: u64, then: u64| bytes(now.saturating_sub(then)) as f64 / seconds;
        (per_second(raw.swapouts, was.swapouts), per_second(raw.swapins, was.swapins))
    });
    Figures {
        system: System::Mac,
        total: raw.total,
        used,
        available: raw.total.saturating_sub(used),
        compressed: Some(compressed),
        saved: Some(bytes(raw.compressed_data).saturating_sub(compressed)),
        pressure,
        pressure_fill,
        swap: raw.swap_used.map(|used| Swap { used, total: raw.swap_total }),
        commit: None,
        traffic: Some(Traffic { out_total: bytes(raw.swapouts), in_total: bytes(raw.swapins), rate }),
    }
}

/// Figures for Windows, with the pressure estimated from what is there.
pub fn windows_figures(raw: &WindowsRaw) -> Figures {
    let used = raw.total.saturating_sub(raw.available);
    let free = ratio(raw.available, raw.total);
    let promised = match (raw.commit_used, raw.commit_limit) {
        (Some(used), Some(limit)) if limit > 0 => Some(ratio(used, limit)),
        _ => None,
    };
    // An estimate: Windows has no pressure level. Little available memory, or most of
    // what may be promised already promised, is what makes programs wait.
    let committed = promised.unwrap_or(0.0);
    let pressure = if raw.total == 0 {
        None
    } else if free < 0.10 || committed >= 0.90 {
        Some(Pressure::Critical)
    } else if free < 0.20 || committed >= 0.75 {
        Some(Pressure::Warning)
    } else {
        Some(Pressure::Normal)
    };
    Figures {
        system: System::Windows,
        total: raw.total,
        used,
        available: raw.available.min(raw.total),
        compressed: raw.compressed,
        saved: None,
        pressure,
        pressure_fill: (1.0 - free).max(committed).clamp(0.0, 1.0),
        swap: raw.page_file_used.map(|used| Swap { used, total: raw.page_file_total }),
        commit: raw.commit_used.zip(raw.commit_limit),
        traffic: None,
    }
}

impl Figures {
    /// The stacked bar: memory in use by apps and the system, compressed memory, and
    /// available memory, as fractions of physical memory. Each is clamped, and together
    /// they never pass 1.
    pub fn bar(&self) -> [f64; 3] {
        let compressed = self.compressed.unwrap_or(0).min(self.used);
        let busy = ratio(self.used - compressed, self.total);
        let squeezed = ratio(compressed, self.total).min(1.0 - busy);
        let free = ratio(self.available, self.total).min(1.0 - busy - squeezed);
        [busy, squeezed, free.max(0.0)]
    }

    /// How full the swap bar is. A page file has a real size to fill. A Mac's swap file
    /// has none, so the bar compares swap with the size of the RAM.
    pub fn swap_fill(&self) -> f64 {
        match self.swap {
            Some(Swap { used, total: Some(total) }) if self.system == System::Windows => ratio(used, total),
            Some(Swap { used, .. }) => ratio(used, self.total),
            None => 0.0,
        }
    }

    /// One plain sentence on how things stand.
    pub fn verdict(&self) -> &'static str {
        match self.pressure {
            None => "Memory pressure could not be read.",
            Some(Pressure::Normal) => "Memory is fine.",
            Some(Pressure::Warning) => "Memory is getting tight. Quitting apps you are not using will help.",
            Some(Pressure::Critical) => "Memory is very short, and the computer will feel slow. Quit big apps.",
        }
    }

    fn swap_name(&self) -> &'static str {
        match self.system {
            System::Mac => "Swap",
            System::Windows => "Page file",
        }
    }

    /// "RAM 5.9 / 8 GB \u{b7} Pressure Normal \u{b7} Swap 1.2 GB", leaving out what is not available.
    pub fn summary(&self, bytes: &dyn Fn(u64) -> String) -> String {
        let mut parts = vec![format!("RAM {} / {}", bytes(self.used), bytes(self.total))];
        if let Some(p) = self.pressure {
            parts.push(format!("Pressure {}", p.label(self.system)));
        }
        if let Some(swap) = self.swap {
            parts.push(format!("{} {}", self.swap_name(), bytes(swap.used)));
        }
        parts.join(" \u{b7} ")
    }

    /// The rows of the expanded card, top to bottom.
    pub fn rows(&self, bytes: &dyn Fn(u64) -> String) -> Vec<Row> {
        let row = |label: &'static str, value: String, hint: String| Row { label, value, hint, pressure: None };
        let na = || "Not available".to_owned();
        let mut rows = Vec::new();
        let (physical, in_use) = match self.system {
            System::Mac => ("Physical memory", "Memory used"),
            System::Windows => ("Physical memory", "In use"),
        };
        rows.push(row(physical, bytes(self.total), "The memory installed in this computer.".to_owned()));
        rows.push(row(
            in_use,
            bytes(self.used),
            match self.system {
                System::Mac => "App memory, system memory that cannot move (wired) and compressed memory. \
                                The same as \u{201c}Memory Used\u{201d} in Activity Monitor. Cached files are not counted."
                    .to_owned(),
                System::Windows => "Memory in use by programs and the system, including compressed memory.".to_owned(),
            },
        ));
        rows.push(row(
            "Available",
            bytes(self.available),
            match self.system {
                System::Mac => {
                    "Free memory plus cached files, which the Mac drops the moment an app needs room.".to_owned()
                }
                System::Windows => "Memory a program could use right away.".to_owned(),
            },
        ));
        rows.push(Row {
            label: "Pressure",
            value: self.pressure.map_or_else(na, |p| {
                let word = p.label(self.system);
                if self.system == System::Windows { format!("{word} (estimate)") } else { word.to_owned() }
            }),
            hint: match self.system {
                System::Mac => "How hard the Mac is working to find memory, as in Activity Monitor's graph. \
                                Normal is fine, Warning means it is compressing and swapping, Critical means it is struggling."
                    .to_owned(),
                System::Windows => "Windows has no pressure reading. This is worked out from how little memory is \
                                    available and how much of the commit limit is promised."
                    .to_owned(),
            },
            pressure: self.pressure,
        });
        let saved = self.saved.filter(|s| *s > 0).map(|s| format!(" (saves {})", bytes(s)));
        rows.push(row(
            "Compressed",
            self.compressed.map_or_else(na, |c| format!("{}{}", bytes(c), saved.unwrap_or_default())),
            "Memory the system squeezes to avoid using the disk. It takes RAM too, but less than the data would."
                .to_owned(),
        ));
        match self.system {
            System::Mac => {
                let hint = match self.swap {
                    Some(Swap { total: Some(total), .. }) => format!(
                        "Swap is disk space macOS borrows when RAM is full. A little is normal; lots means the Mac is short of memory. \
                         The swap file is {} now and grows as needed.",
                        bytes(total)
                    ),
                    _ => "Swap is disk space macOS borrows when RAM is full. A little is normal; lots means the Mac is short of memory."
                        .to_owned(),
                };
                rows.push(row("Swap used", self.swap.map_or_else(na, |s| bytes(s.used)), hint));
                rows.push(row(
                    "Swap activity",
                    self.traffic.map_or_else(na, |t| activity(t, bytes)),
                    "How fast memory is being moved to and from the disk right now. Busy swapping makes the Mac slow."
                        .to_owned(),
                ));
                rows.push(row(
                    "Swap since boot",
                    self.traffic.map_or_else(na, |t| format!("{} out, {} in", bytes(t.out_total), bytes(t.in_total))),
                    "Everything moved to and from the swap file since start-up. Large totals are normal on a Mac that has been on for weeks."
                        .to_owned(),
                ));
            }
            System::Windows => {
                rows.push(row(
                    "Commit",
                    self.commit.map_or_else(na, |(used, limit)| format!("{} of {}", bytes(used), bytes(limit))),
                    "Virtual memory: what programs have been promised, against the most Windows will promise (RAM plus page files). \
                     It is not all in use."
                        .to_owned(),
                ));
                rows.push(row(
                    "Page file used",
                    self.swap.map_or_else(na, |s| match s.total {
                        Some(total) => format!("{} of {}", bytes(s.used), bytes(total)),
                        None => bytes(s.used),
                    }),
                    "Disk space Windows uses when RAM is full. A little is normal; lots means the computer is short of memory."
                        .to_owned(),
                ));
            }
        }
        rows
    }
}

/// What the swap is doing now: "Quiet", "2 MB/s in", "1.2 MB/s out, 3 MB/s in", or "Measuring" until
/// there are two readings.
fn activity(traffic: Traffic, bytes: &dyn Fn(u64) -> String) -> String {
    let Some((out, into)) = traffic.rate else { return "Measuring\u{2026}".to_owned() };
    // Less than a byte a second is idle, not worth a number.
    let parts: Vec<String> = [(out, "out"), (into, "in")]
        .into_iter()
        .filter(|(rate, _)| *rate >= 1.0)
        .map(|(rate, way)| format!("{}/s {way}", bytes(rate as u64)))
        .collect();
    if parts.is_empty() { "Quiet".to_owned() } else { parts.join(", ") }
}

/// One line of the expanded card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub label: &'static str,
    pub value: String,
    /// A short plain-English explanation, shown as a tooltip.
    pub hint: String,
    /// Set on the pressure row, whose value is drawn after a coloured dot.
    pub pressure: Option<Pressure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn gb(bytes: u64) -> String {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }

    /// A real reading from an 8 GB Mac under pressure (16 KB pages).
    fn busy_mac() -> MacRaw {
        MacRaw {
            total: 8 * GB,
            page_size: 16384,
            wired: 127_431,
            purgeable: 2,
            internal: 89_282,
            compressor: 213_945,
            compressed_data: 380_806,
            swapins: 96_519_812,
            swapouts: 106_004_372,
            swap_total: Some(10 * 1024 * 1024 * 1024),
            swap_used: Some(9_463_000_000),
            pressure_level: Some(2),
            free_percent: Some(29),
        }
    }

    #[test]
    fn mac_memory_used_follows_activity_monitor() {
        let f = mac_figures(&busy_mac(), None);
        let page = 16384;
        assert_eq!(f.used, (89_280 + 127_431 + 213_945) * page);
        assert_eq!(f.available, f.total - f.used);
        assert_eq!(f.compressed, Some(213_945 * page));
        assert_eq!(f.saved, Some((380_806 - 213_945) * page));
        assert_eq!(f.pressure, Some(Pressure::Warning));
        assert!((f.pressure_fill - 0.71).abs() < 1e-9);
    }

    #[test]
    fn purgeable_larger_than_internal_cannot_go_negative() {
        let raw = MacRaw { total: GB, page_size: 4096, internal: 5, purgeable: 9, ..Default::default() };
        assert_eq!(mac_figures(&raw, None).used, 0);
    }

    #[test]
    fn used_never_passes_total() {
        let raw = MacRaw { total: GB, page_size: 4096, wired: 10_000_000, ..Default::default() };
        let f = mac_figures(&raw, None);
        assert_eq!((f.used, f.available), (GB, 0));
        assert!(f.bar().iter().sum::<f64>() <= 1.0 + 1e-12);
    }

    #[test]
    fn pressure_levels() {
        assert_eq!(Pressure::from_level(1), Some(Pressure::Normal));
        assert_eq!(Pressure::from_level(2), Some(Pressure::Warning));
        assert_eq!(Pressure::from_level(4), Some(Pressure::Critical));
        assert_eq!(Pressure::from_level(3), None);
        assert_eq!(Pressure::from_free_percent(80), Pressure::Normal);
        assert_eq!(Pressure::from_free_percent(29), Pressure::Warning);
        assert_eq!(Pressure::from_free_percent(5), Pressure::Critical);
        assert_eq!(Pressure::Warning.label(System::Mac), "Warning");
        assert_eq!(Pressure::Warning.label(System::Windows), "Rising");
        assert_eq!(Pressure::Critical.label(System::Windows), "High");
    }

    #[test]
    fn unknown_level_falls_back_to_the_free_percentage() {
        let raw = MacRaw { pressure_level: None, free_percent: Some(60), ..busy_mac() };
        assert_eq!(mac_figures(&raw, None).pressure, Some(Pressure::Normal));
        let none = MacRaw { pressure_level: None, free_percent: None, ..busy_mac() };
        let f = mac_figures(&none, None);
        assert_eq!((f.pressure, f.pressure_fill), (None, 0.0));
        assert!(f.rows(&gb).iter().any(|r| r.label == "Pressure" && r.value == "Not available"));
    }

    #[test]
    fn bar_is_clamped_and_zero_safe() {
        let zero = mac_figures(&MacRaw::default(), None);
        assert_eq!(zero.bar(), [0.0, 0.0, 0.0]);
        assert_eq!(zero.swap_fill(), 0.0);
        let f = mac_figures(&busy_mac(), None);
        let [busy, squeezed, free] = f.bar();
        assert!(busy > 0.0 && squeezed > 0.0 && free >= 0.0);
        assert!(busy + squeezed + free <= 1.0 + 1e-12);
        let odd = Figures { compressed: Some(99 * GB), ..f };
        assert!(odd.bar().iter().sum::<f64>() <= 1.0 + 1e-12);
    }

    #[test]
    fn swap_rate_needs_two_readings() {
        let before = busy_mac();
        let now = MacRaw { swapouts: before.swapouts + 640, swapins: before.swapins + 64, ..before };
        let first = mac_figures(&now, None);
        assert_eq!(first.traffic.unwrap().rate, None);
        let f = mac_figures(&now, Some((&before, 2.0)));
        let (out, into) = f.traffic.unwrap().rate.unwrap();
        assert_eq!(out, 640.0 * 16384.0 / 2.0);
        assert_eq!(into, 64.0 * 16384.0 / 2.0);
        // A counter that went backwards (a restart of the counter) is not a negative rate.
        let backwards = mac_figures(&before, Some((&now, 2.0)));
        assert_eq!(backwards.traffic.unwrap().rate, Some((0.0, 0.0)));
        assert!(mac_figures(&now, Some((&before, 0.0))).traffic.unwrap().rate.is_none());
    }

    #[test]
    fn mac_swap_bar_compares_with_ram() {
        let raw = MacRaw { swap_used: Some(2 * GB), ..busy_mac() };
        assert_eq!(mac_figures(&raw, None).swap_fill(), 0.25);
        let huge = MacRaw { swap_used: Some(100 * GB), ..busy_mac() };
        assert_eq!(mac_figures(&huge, None).swap_fill(), 1.0);
        let none = MacRaw { swap_used: None, swap_total: None, ..busy_mac() };
        assert!(
            mac_figures(&none, None).rows(&gb).iter().any(|r| r.label == "Swap used" && r.value == "Not available")
        );
    }

    fn pc(available: u64, commit_used: u64) -> WindowsRaw {
        WindowsRaw {
            total: 16 * GB,
            available,
            commit_used: Some(commit_used),
            commit_limit: Some(24 * GB),
            page_file_used: Some(GB),
            page_file_total: Some(8 * GB),
            compressed: None,
        }
    }

    #[test]
    fn windows_pressure_is_an_estimate_from_available_and_commit() {
        assert_eq!(windows_figures(&pc(8 * GB, 10 * GB)).pressure, Some(Pressure::Normal));
        assert_eq!(windows_figures(&pc(2 * GB, 10 * GB)).pressure, Some(Pressure::Warning));
        assert_eq!(windows_figures(&pc(8 * GB, 19 * GB)).pressure, Some(Pressure::Warning));
        assert_eq!(windows_figures(&pc(GB, 10 * GB)).pressure, Some(Pressure::Critical));
        assert_eq!(windows_figures(&pc(8 * GB, 23 * GB)).pressure, Some(Pressure::Critical));
        assert_eq!(windows_figures(&WindowsRaw::default()).pressure, None);
    }

    #[test]
    fn windows_figures_and_rows() {
        let f = windows_figures(&pc(6 * GB, 12 * GB));
        assert_eq!((f.used, f.available), (10 * GB, 6 * GB));
        assert_eq!(f.swap_fill(), 0.125);
        assert_eq!(f.bar()[2], 6.0 / 16.0);
        let rows = f.rows(&gb);
        let value = |label: &str| rows.iter().find(|r| r.label == label).map(|r| r.value.clone());
        assert_eq!(value("Commit").as_deref(), Some("12.0 GB of 24.0 GB"));
        assert_eq!(value("Page file used").as_deref(), Some("1.0 GB of 8.0 GB"));
        assert_eq!(value("Compressed").as_deref(), Some("Not available"));
        assert_eq!(value("Pressure").as_deref(), Some("Normal (estimate)"));
        let none = windows_figures(&WindowsRaw { commit_used: None, page_file_used: None, ..pc(6 * GB, 0) });
        let rows = none.rows(&gb);
        assert!(rows.iter().any(|r| r.label == "Commit" && r.value == "Not available"));
        assert!(rows.iter().any(|r| r.label == "Page file used" && r.value == "Not available"));
    }

    #[test]
    fn summary_line() {
        let raw = MacRaw { swap_used: Some(GB + GB / 5), pressure_level: Some(1), ..busy_mac() };
        let f = mac_figures(&raw, None);
        let line = f.summary(&gb);
        assert!(line.starts_with("RAM 6.") && line.contains(" / 8.0 GB"), "{line}");
        assert!(line.ends_with("Pressure Normal \u{b7} Swap 1.2 GB"), "{line}");
        let bare = Figures { pressure: None, swap: None, ..f };
        assert!(!bare.summary(&gb).contains("Pressure"));
        let win = windows_figures(&pc(6 * GB, 12 * GB)).summary(&gb);
        assert!(win.contains("Page file 1.0 GB"), "{win}");
    }

    #[test]
    fn activity_wording() {
        let quiet = Traffic { out_total: GB, in_total: 2 * GB, rate: Some((0.0, 0.5)) };
        assert_eq!(activity(quiet, &gb), "Quiet");
        let busy = Traffic { rate: Some((2.0 * GB as f64, 0.0)), ..quiet };
        assert_eq!(activity(busy, &gb), "2.0 GB/s out");
        let both = Traffic { rate: Some((GB as f64, GB as f64)), ..quiet };
        assert_eq!(activity(both, &gb), "1.0 GB/s out, 1.0 GB/s in");
        assert_eq!(activity(Traffic { rate: None, ..quiet }, &gb), "Measuring\u{2026}");
    }

    #[test]
    fn mac_rows_are_in_order() {
        let rows = mac_figures(&busy_mac(), None).rows(&gb);
        let labels: Vec<_> = rows.iter().map(|r| r.label).collect();
        assert_eq!(
            labels,
            [
                "Physical memory",
                "Memory used",
                "Available",
                "Pressure",
                "Compressed",
                "Swap used",
                "Swap activity",
                "Swap since boot"
            ]
        );
        assert!(rows.iter().all(|r| !r.hint.is_empty()));
        assert!(rows[5].hint.contains("A little is normal"));
        assert_eq!(rows[3].pressure, Some(Pressure::Warning));
    }
}
