//! Processor, memory and temperature for the top bar. Read only while they are shown.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Load {
    /// Busy and total ticks since boot, to compare with the next reading.
    ticks: (u64, u64),
    pub cpu: Option<u8>,
    pub memory: u8,
    pub used: f32,
    pub total: f32,
    pub heat: Option<i32>,
}
fn ticks(stat: &str) -> Option<(u64, u64)> {
    let all: Vec<u64> = stat
        .lines()
        .next()?
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|n| n.parse().ok())
        .collect();
    let idle = all.get(3)? + all.get(4)?;
    let total = all.iter().sum();
    Some((total - idle, total))
}
fn memory(info: &str) -> Option<(f32, f32)> {
    let get = |key: &str| {
        info.lines()
            .find_map(|l| l.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<f32>()
            .ok()
            .map(|kb| kb / 1_048_576.)
    };
    let total = get("MemTotal:")?;
    Some((total - get("MemAvailable:")?, total))
}
/// The processor package if the kernel names one, otherwise the first zone.
fn heat() -> Option<i32> {
    let zones: Vec<_> = std::fs::read_dir("/sys/class/thermal")
        .ok()?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("thermal_zone"))
        })
        .collect();
    let kind = |p: &std::path::PathBuf| {
        std::fs::read_to_string(p.join("type"))
            .is_ok_and(|s| matches!(s.trim(), "x86_pkg_temp" | "cpu-thermal" | "k10temp"))
    };
    let zone = zones
        .iter()
        .find(|p| kind(p))
        .or_else(|| zones.iter().min())?;
    let raw: i32 = std::fs::read_to_string(zone.join("temp"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(raw / 1000)
}
impl Load {
    pub fn read(before: Option<Self>) -> Self {
        let file = |p| std::fs::read_to_string(p).unwrap_or_default();
        let now = ticks(&file("/proc/stat")).unwrap_or_default();
        let (used, total) = memory(&file("/proc/meminfo")).unwrap_or((0., 1.));
        Self {
            ticks: now,
            cpu: before.and_then(|b| share(b.ticks, now)),
            memory: (used / total * 100.).round() as u8,
            used,
            total,
            heat: heat(),
        }
    }
}
fn share(before: (u64, u64), now: (u64, u64)) -> Option<u8> {
    let total = now.1.checked_sub(before.1).filter(|t| *t > 0)?;
    Some((now.0.saturating_sub(before.0) * 100 / total).min(100) as u8)
}

/// Charge in percent and whether it is connected to power. Mice have batteries too.
pub fn battery() -> Option<(u8, bool)> {
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| read(p.join("type")).trim() == "Battery")
        .filter(|p| read(p.join("scope")).trim() != "Device")
        .find_map(|p| {
            let charge: u8 = read(p.join("capacity")).trim().parse().ok()?;
            let plain = read(p.join("status")).trim() == "Discharging";
            Some((charge.min(100), !plain))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_kernel_counters() {
        let a = ticks("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 1 1 1").unwrap();
        assert_eq!(a, (200, 1000));
        assert_eq!(share(a, (250, 1200)), Some(25));
        assert_eq!(share(a, a), None);
        let (used, total) =
            memory("MemTotal: 4194304 kB\nMemFree: 1 kB\nMemAvailable: 1048576 kB\n").unwrap();
        assert_eq!((used, total), (3., 4.));
    }
}
