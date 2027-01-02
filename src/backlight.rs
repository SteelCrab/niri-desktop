//! Hardware brightness shared by the panel, settings and brightness keys.
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, sync::OnceCell, time::timeout};
use zbus::Connection;

pub const MIN_BRIGHTNESS: u8 = 3;
const ROOT: &str = "/sys/class/backlight";
const LIMIT: Duration = Duration::from_secs(2);
const MISSING: &str = "노트북 화면의 밝기를 읽지 못했습니다";
const FAILED: &str = "노트북 화면의 밝기를 바꾸지 못했습니다";

fn number(dir: &Path, file: &str) -> Option<u32> {
    fs::read_to_string(dir.join(file)).ok()?.trim().parse().ok()
}

fn maximum(dir: &Path) -> Option<u32> {
    number(dir, "max_brightness").filter(|n| *n > 0)
}

fn read_from(root: &Path) -> Option<(String, u8)> {
    // Keep the same device across polls, even if the panel is currently dark.
    let mut paths: Vec<_> = fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths.iter().find_map(|path| {
        let device = path.file_name()?.to_str()?;
        let max = u64::from(maximum(path)?);
        let now = u64::from(number(path, "brightness")?);
        let percent = (now * 100 + max / 2) / max;
        (now <= max).then(|| (device.to_owned(), percent as u8))
    })
}

pub fn read() -> Option<(String, u8)> {
    read_from(Path::new(ROOT))
}

fn raw(max: u32, percent: u8) -> u32 {
    let percent = percent.clamp(MIN_BRIGHTNESS, 100);
    ((u64::from(max) * u64::from(percent) + 50) / 100).max(1) as u32
}

// logind checks the active session. No membership in the video group is needed.
async fn request(device: &str, level: u32) -> zbus::Result<()> {
    static BUS: OnceCell<Connection> = OnceCell::const_new();
    let bus = BUS.get_or_try_init(Connection::system).await?;
    bus.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1/session/auto",
        Some("org.freedesktop.login1.Session"),
        "SetBrightness",
        &("backlight", device, level),
    )
    .await?;
    Ok(())
}

pub async fn set(device: &str, percent: u8) -> Result<(), &'static str> {
    let max = maximum(&Path::new(ROOT).join(device)).ok_or(MISSING)?;
    let level = raw(max, percent);
    if matches!(timeout(LIMIT, request(device, level)).await, Ok(Ok(()))) {
        return Ok(());
    }

    // Use the same absolute target if logind is unavailable or slow.
    let mut cmd = Command::new("brightnessctl");
    cmd.args([
        "-q",
        "-c",
        "backlight",
        "-d",
        device,
        "set",
        &level.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    match timeout(LIMIT, cmd.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(FAILED),
    }
}

pub async fn step(up: bool) -> Result<(), &'static str> {
    let (device, now) = read().ok_or(MISSING)?;
    let next = if up { now + 10 } else { now.saturating_sub(10) };
    set(&device, next).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_to_the_panel_range_without_turning_it_off() {
        assert_eq!(raw(420, 50), 210);
        assert_eq!(raw(420, 0), raw(420, MIN_BRIGHTNESS));
        assert_eq!(raw(3, 0), 1);
        assert_eq!(raw(3, 50), 2);
        assert_eq!(raw(u32::MAX, 255), u32::MAX);
    }

    #[test]
    fn picks_first_valid_panel_even_at_zero() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let panel = |name: &str, now: &str, max: &str| {
            let path = root.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("brightness"), now).unwrap();
            fs::write(path.join("max_brightness"), max).unwrap();
        };
        panel("a", "0", "0");
        panel("b", "bad", "100");
        assert_eq!(read_from(root), None);
        panel("z", "2", "3");
        assert_eq!(read_from(root), Some(("z".into(), 67)));
        panel("apple-panel-bl", "0\n", "420\n");
        assert_eq!(read_from(root), Some(("apple-panel-bl".into(), 0)));
    }
}
