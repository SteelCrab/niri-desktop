//! System control panel. All slow commands run outside the iced event loop.
use iced::{
    Alignment::Center,
    Element, Font,
    Length::Fill,
    Task,
    widget::{
        button, column, container, progress_bar, row, scrollable, slider, text, text_input, tooltip,
    },
};
use serde_json::Value;
use std::{
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const ICON: Font = Font::with_name("FiraCode Nerd Font Propo");
const IFACE: &str = "org.gnome.desktop.interface";
const SINK: &str = "@DEFAULT_AUDIO_SINK@";
const PROFILES: [(&str, &str); 3] = [
    ("power-saver", "절전"),
    ("balanced", "균형"),
    ("performance", "고성능"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Home,
    Wifi,
    Bluetooth,
}

// Neither iced's message debugger nor a command line should ever contain a password.
#[derive(Default, Clone)]
pub struct Password(String);
impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[비공개]")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Theme(bool),
    Mute,
    Sound(u8),
    Light(Option<String>, u8),
    Profile(&'static str),
    Media(String, &'static str),
    Fullscreen,
    Network,
    WifiPower(bool),
    WifiScan,
    Disconnect(String),
    Join(String, bool),
    BluePower(bool),
    BlueScan,
    Pair(String),
    Blue(&'static str, String),
}

#[derive(Debug, Clone)]
pub enum Msg {
    Settings,
    Close,
    Wallpaper,
    Capture,
    Wifi,
    Bluetooth,
    Back,
    Volume(u8),
    Brightness(u8),
    Commit(bool, u64),
    Action(Action),
    Password(Password),
    Submit,
    Cancel,
    PairCode(String, bool),
    Answer(bool),
    Refreshed(Arc<Snapshot>),
    Finished(Action, bool),
    Ignore,
}

#[derive(Debug, Clone, Default)]
struct Overview {
    wired: bool,
    wireless: bool,
    battery: Option<(u8, bool)>,
    sound: Option<(u8, bool)>,
}

#[derive(Debug, Clone, Default)]
struct Media {
    playing: bool,
    player: String,
    title: String,
    artist: String,
    progress: Option<f32>,
}

#[derive(Debug, Clone, Default)]
struct Radio {
    enabled: bool,
    available: bool,
    blocked: bool,
    device: String,
    peers: Vec<Peer>,
}

#[derive(Debug, Clone)]
struct Peer {
    name: String,
    address: String,
    connected: bool,
    saved: bool,
    strength: Option<u8>,
    locked: bool,
    enterprise: bool,
}

#[derive(Debug, Clone, Default)]
struct Detail {
    wifi: Radio,
    blue: Radio,
    dark: bool,
    sink: String,
    profiles: Vec<&'static str>,
    profile: String,
    media: Option<Media>,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    time: Instant,
    overview: Overview,
    panel: Option<(String, u8)>,
    detail: Option<Detail>,
    tab: Tab,
}

pub struct Control {
    overview: Overview,
    detail: Detail,
    tab: Tab,
    panel: Option<String>,
    brightness: u8,
    remote: u8,
    volume: u8,
    serial: [u64; 2],
    dragging: [bool; 2],
    writing: [bool; 2],
    busy: Option<Action>,
    confirmation: Option<(Action, Instant)>,
    code: Option<(String, bool)>,
    pairing: Option<watch::Sender<Option<bool>>>,
    password: Password,
    asking: Option<String>,
    feedback: &'static str,
    updated: Instant,
}

fn light_path() -> Option<PathBuf> {
    Some(dirs::state_dir()?.join("niri-control/light"))
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn run(args: &[&str], timeout: &str, password: Option<&Password>) -> Option<String> {
    let mut child = Command::new("timeout")
        .args(["-k", "1", timeout])
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(if password.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if password.is_some() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let (Some(secret), Some(mut input)) = (password, child.stdin.take()) {
        let _ = writeln!(input, "{}", secret.0);
    }
    let out = child.wait_with_output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_owned()
    })
}

fn query(args: &[&str]) -> String {
    run(args, "1.5", None).unwrap_or_default()
}
fn execute(args: &[&str]) -> bool {
    run(args, "5", None).is_some()
}

fn overview() -> Overview {
    let mut info = Overview::default();
    for item in fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = item.path();
        if read(path.join("operstate")) != "up" {
            continue;
        }
        let name = item.file_name();
        let name = name.to_string_lossy();
        info.wireless |= path.join("wireless").exists() || name.starts_with("wl");
        info.wired |= name.starts_with("en") || name.starts_with("eth");
    }
    for item in fs::read_dir("/sys/class/power_supply")
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = item.path();
        if read(path.join("type")) == "Battery"
            && read(path.join("scope")) != "Device"
            && let Ok(percent) = read(path.join("capacity")).parse()
        {
            info.battery = Some((percent, read(path.join("status")) == "Charging"));
            break;
        }
    }
    let volume = query(&["wpctl", "get-volume", SINK]);
    if let Some(level) = volume
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<f32>().ok())
    {
        info.sound = Some(((level * 100.).round() as u8, volume.contains("[MUTED]")));
    }
    info
}

fn panel_brightness() -> Option<(String, u8)> {
    for item in fs::read_dir("/sys/class/backlight").ok()?.flatten() {
        let path = item.path();
        let (Ok(now), Ok(max)) = (
            read(path.join("brightness")).parse::<u64>(),
            read(path.join("max_brightness")).parse::<u64>(),
        ) else {
            continue;
        };
        if now == 0 || max == 0 {
            continue;
        }
        let outputs: Value =
            serde_json::from_str(&query(&["niri", "msg", "-j", "outputs"])).ok()?;
        if outputs.as_object()?.iter().any(|(name, out)| {
            ["eDP", "LVDS", "DSI"].iter().any(|p| name.starts_with(p))
                && !out["current_mode"].is_null()
        }) {
            return Some((
                item.file_name().into_string().ok()?,
                ((now * 100 + max / 2) / max).clamp(3, 100) as u8,
            ));
        }
    }
    None
}

// nmcli's terse output escapes both ':' and '\' in access point names.
fn fields(line: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut field = String::new();
    let mut escape = false;
    for c in line.chars() {
        match (escape, c) {
            (false, ':') => result.push(std::mem::take(&mut field)),
            (false, '\\') => {
                escape = true;
                continue;
            }
            _ => field.push(c),
        }
        escape = false;
    }
    result.push(field);
    result
}

fn wifi(detail: bool) -> Radio {
    let mut radio = Radio::default();
    let status = query(&["nmcli", "-t", "-f", "DEVICE,TYPE,STATE", "device", "status"]);
    for line in status.lines() {
        if let [device, kind, state] = fields(line).as_slice()
            && kind == "wifi"
        {
            radio.device = device.clone();
            radio.available = true;
            if state == "connected" {
                break;
            }
        }
    }
    if !radio.available {
        return radio;
    }
    let state = query(&["nmcli", "-t", "-f", "WIFI-HW,WIFI", "general"]);
    radio.blocked = state.starts_with("disabled:");
    radio.enabled = state == "enabled:enabled";
    if !detail || !radio.enabled {
        return radio;
    }

    let saved = query(&["nmcli", "-t", "-f", "NAME,TYPE", "connection", "show"]);
    let aps = query(&[
        "nmcli",
        "-t",
        "-f",
        "IN-USE,SSID,SIGNAL,SECURITY",
        "device",
        "wifi",
        "list",
        "ifname",
        &radio.device,
        "--rescan",
        "no",
    ]);
    for line in aps.lines() {
        let columns = fields(line);
        let [active, name, signal, security] = columns.as_slice() else {
            continue;
        };
        if name.is_empty() || name.contains(['\r', '\n']) {
            continue;
        }
        let peer = Peer {
            name: name.clone(), address: name.clone(), connected: active == "*",
            saved: saved.lines().any(|line| matches!(fields(line).as_slice(), [n, kind] if n==name && kind=="802-11-wireless")),
            strength: signal.parse().ok(), locked: !security.is_empty() && security != "--",
            enterprise: security.contains("802.1X") || security.contains("WEP"),
        };
        radio.peers.push(peer);
    }
    radio
        .peers
        .sort_by_key(|p| (p.name.clone(), !p.connected, std::cmp::Reverse(p.strength)));
    radio.peers.dedup_by(|a, b| a.name == b.name);
    radio
        .peers
        .sort_by_key(|p| (!p.connected, std::cmp::Reverse(p.strength)));
    radio
}

fn bluetooth(detail: bool) -> Radio {
    let mut radio = Radio::default();
    let raw = query(&[
        "busctl",
        "--json=short",
        "call",
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
        "GetManagedObjects",
    ]);
    let Ok(json) = serde_json::from_str::<Value>(&raw) else {
        return radio;
    };
    let Some(devices) = json["data"][0].as_object() else {
        return radio;
    };
    let Some((adapter, info)) = devices
        .iter()
        .find(|(_, d)| d.get("org.bluez.Adapter1").is_some())
    else {
        return radio;
    };
    radio.available = true;
    radio.device = adapter.to_owned();
    radio.enabled = info["org.bluez.Adapter1"]["Powered"]["data"] == true;
    if !detail || !radio.enabled {
        return radio;
    }
    for item in devices.values() {
        let d = &item["org.bluez.Device1"];
        if d["Adapter"]["data"].as_str() != Some(adapter) {
            continue;
        }
        let (Some(name), Some(mac)) = (d["Alias"]["data"].as_str(), d["Address"]["data"].as_str())
        else {
            continue;
        };
        let saved = d["Paired"]["data"] == true;
        let connected = d["Connected"]["data"] == true;
        if !saved && !connected && d["Name"]["data"].is_null() {
            continue;
        }
        radio.peers.push(Peer {
            name: name.to_owned(),
            address: mac.to_owned(),
            saved,
            connected,
            strength: item["org.bluez.Battery1"]["Percentage"]["data"]
                .as_u64()
                .map(|n| n as u8),
            locked: false,
            enterprise: false,
        });
    }
    radio
        .peers
        .sort_by_key(|p| (!p.connected, !p.saved, p.name.clone()));
    radio
}

fn media(raw: &str, current: &str) -> Option<Media> {
    raw.lines()
        .filter_map(|line| {
            let cols = line.split('\x1f').collect::<Vec<_>>();
            let [state, player, title, artist, pos, length] = cols.as_slice() else {
                return None;
            };
            if !matches!(*state, "Playing" | "Paused") || title.trim().is_empty() {
                return None;
            }
            let progress = pos
                .parse::<f32>()
                .ok()
                .zip(length.parse::<f32>().ok())
                .filter(|(p, l)| p.is_finite() && l.is_finite() && *l > 0.)
                .map(|(p, l)| (p / l).clamp(0., 1.));
            Some(Media {
                playing: *state == "Playing",
                player: player.to_string(),
                title: title.trim().to_owned(),
                artist: artist.trim().to_owned(),
                progress,
            })
        })
        .min_by_key(|m| (!m.playing, m.player != current))
}

fn details(tab: Tab, player: &str) -> Detail {
    thread::scope(|threads| {
        let wifi = threads.spawn(|| wifi(tab == Tab::Wifi));
        let blue = threads.spawn(|| bluetooth(tab == Tab::Bluetooth));
        let song = threads.spawn(|| media(&query(&["playerctl", "-a", "metadata", "--format",
            "{{status}}\x1f{{playerInstance}}\x1f{{title}}\x1f{{artist}}\x1f{{position}}\x1f{{mpris:length}}"]), player));
        let profiles = query(&["powerprofilesctl", "list"]);
        let active = profiles
            .lines()
            .find_map(|line| line.strip_prefix('*'))
            .unwrap_or("")
            .trim()
            .trim_end_matches(':');
        Detail {
            dark: query(&["gsettings", "get", IFACE, "color-scheme"]).contains("prefer-dark"),
            sink: query(&["pactl", "get-default-sink"]),
            profile: active.to_owned(),
            profiles: PROFILES
                .iter()
                .filter_map(|(id, _)| profiles.contains(&format!("{id}:")).then_some(*id))
                .collect(),
            wifi: wifi.join().unwrap_or_default(),
            blue: blue.join().unwrap_or_default(),
            media: song.join().unwrap_or_default(),
        }
    })
}

fn perform(action: &Action, password: Option<&Password>) -> bool {
    match action {
        Action::Theme(dark) => {
            let variant = if *dark { "Yaru-dark" } else { "Yaru" };
            let scheme = if *dark { "prefer-dark" } else { "prefer-light" };
            execute(&["gsettings", "set", IFACE, "gtk-theme", variant])
                && execute(&["gsettings", "set", IFACE, "color-scheme", scheme])
        }
        Action::Mute => execute(&["wpctl", "set-mute", SINK, "toggle"]),
        Action::Sound(level) => {
            execute(&["wpctl", "set-volume", SINK, &format!("{level}%")])
                && (*level == 0 || execute(&["wpctl", "set-mute", SINK, "0"]))
        }
        Action::Light(Some(device), level) => {
            panel_brightness().is_some_and(|(panel, _)| panel == *device)
                && execute(&[
                    "brightnessctl",
                    "-q",
                    "-d",
                    device,
                    "set",
                    &format!("{}%", level.max(&3)),
                ])
        }
        Action::Light(None, level) => light_path().is_some_and(|file| {
            file.parent().is_some_and(|p| fs::create_dir_all(p).is_ok())
                && fs::write(file, level.to_string()).is_ok()
        }),
        Action::Profile(profile) => execute(&["powerprofilesctl", "set", profile]),
        Action::Media(player, cmd) => execute(&["playerctl", "-p", player, cmd]),
        Action::Fullscreen => execute(&["niri", "msg", "action", "fullscreen-window"]),
        Action::Network => {
            if let Ok(mut child) = Command::new("nm-connection-editor")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                thread::spawn(move || {
                    let _ = child.wait();
                });
                true
            } else {
                false
            }
        }
        Action::WifiPower(on) => {
            execute(&["nmcli", "radio", "wifi", if *on { "on" } else { "off" }])
        }
        Action::WifiScan => execute(&["nmcli", "device", "wifi", "rescan"]),
        Action::Disconnect(device) => execute(&["nmcli", "device", "disconnect", device]),
        Action::Join(name, _) => {
            let mut args = vec!["nmcli", "-w", "20"];
            if password.is_some() {
                args.push("--ask");
            }
            args.extend(["device", "wifi", "connect", name]);
            run(&args, "22", password).is_some()
        }
        Action::BluePower(on) => {
            execute(&["bluetoothctl", "power", if *on { "on" } else { "off" }])
        }
        Action::BlueScan => {
            run(&["bluetoothctl", "--timeout", "6", "scan", "on"], "8", None).is_some()
        }
        Action::Pair(_) => false, // Handled by the asynchronous BlueZ pairing agent.
        Action::Blue(command, device) => run(
            &["bluetoothctl", "--timeout", "20", command, device],
            "22",
            None,
        )
        .is_some(),
    }
}

fn brief(input: &str, width: usize) -> String {
    // Count CJK characters as two cells and prevent unexpected line breaks.
    let mut out = String::new();
    let mut remaining = width;
    for ch in input.chars().filter(|c| !c.is_control()) {
        let cells = if ch.is_ascii() { 1 } else { 2 };
        if remaining < cells {
            out.push('…');
            break;
        }
        remaining -= cells;
        out.push(ch);
    }
    out
}

fn speaker(muted: bool, volume: u8) -> &'static str {
    if muted || volume == 0 {
        "󰝟"
    } else if volume < 50 {
        "󰕿"
    } else {
        "󰕾"
    }
}

impl Default for Control {
    fn default() -> Self {
        Self::new()
    }
}

impl Control {
    pub fn new() -> Self {
        let remote = light_path()
            .and_then(|path| read(path).parse::<u8>().ok())
            .unwrap_or(100)
            .clamp(30, 100);
        Self {
            overview: Overview::default(),
            detail: Detail::default(),
            tab: Tab::Home,
            panel: None,
            brightness: remote,
            remote,
            volume: 0,
            serial: [0; 2],
            dragging: [false; 2],
            writing: [false; 2],
            busy: None,
            confirmation: None,
            code: None,
            pairing: None,
            password: Password::default(),
            asking: None,
            feedback: "",
            updated: Instant::now(),
        }
    }

    pub fn dim(&self) -> f32 {
        if self.panel.is_none() {
            f32::from(100 - self.remote) / 100.
        } else {
            0.
        }
    }

    pub fn collapse(&mut self) {
        self.tab = Tab::Home;
        if let Some(sender) = self.pairing.take() {
            let _ = sender.send(Some(false));
        }
        self.code = None;
        self.asking = None;
        self.password = Password::default();
        self.feedback = "";
        self.confirmation = None;
        self.updated = Instant::now();
    }

    pub fn status(&self) -> String {
        let mut items = vec![
            if self.overview.wired {
                "󰈀"
            } else if self.overview.wireless {
                "󰖩"
            } else {
                "󰖪"
            }
            .to_owned(),
        ];
        if let Some((vol, mute)) = self.overview.sound {
            items.push(if mute {
                speaker(true, vol).to_owned()
            } else {
                format!("{} {vol}%", speaker(false, vol))
            });
        }
        if let Some((charge, charging)) = self.overview.battery {
            let icon = if charging {
                "󰂄"
            } else if charge < 15 {
                "󰁺"
            } else if charge < 55 {
                "󰁾"
            } else {
                "󰁹"
            };
            items.push(format!("{icon} {charge}%"));
        }
        items.join("   ")
    }

    pub fn refresh(&self, open: bool) -> Task<Msg> {
        let tab = self.tab;
        let player = self
            .detail
            .media
            .as_ref()
            .map(|m| m.player.clone())
            .unwrap_or_default();
        let time = Instant::now();
        let panel = self.panel.clone().map(|name| (name, self.brightness));
        let check_panel =
            open || (panel.is_none() && self.remote < 100 && self.overview.sound.is_none());
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let overview = overview();
                    let panel = if check_panel {
                        panel_brightness()
                    } else {
                        panel
                    };
                    let detail = open.then(|| details(tab, &player));
                    Msg::Refreshed(Arc::new(Snapshot {
                        time,
                        overview,
                        panel,
                        detail,
                        tab,
                    }))
                })
                .await
                .unwrap_or(Msg::Ignore)
            },
            |msg| msg,
        )
    }

    fn run_action(&mut self, action: Action) -> Task<Msg> {
        if self.busy.is_some() {
            return Task::none();
        }
        if let Action::Join(name, true) = &action
            && self.asking.as_ref() != Some(name)
        {
            self.asking = Some(name.clone());
            self.password = Password::default();
            self.feedback = "";
            return Task::none();
        }
        let may_disconnect = matches!(
            action,
            Action::WifiPower(false) | Action::Disconnect(_) | Action::Join(..)
        ) && self.overview.wireless
            && !self.overview.wired
            && self.panel.is_none();
        if (may_disconnect || matches!(action, Action::Blue("remove", _)))
            && !self
                .confirmation
                .as_ref()
                .is_some_and(|(prev, t)| *prev == action && t.elapsed() < Duration::from_secs(6))
        {
            self.confirmation = Some((action, Instant::now()));
            self.feedback = if may_disconnect {
                "원격 연결이 끊길 수 있습니다. 계속하려면 다시 누르세요."
            } else {
                "기기를 삭제하려면 다시 누르세요."
            };
            return Task::none();
        }
        let password =
            matches!(action, Action::Join(_, true)).then(|| std::mem::take(&mut self.password));
        self.asking = None;
        self.confirmation = None;
        self.feedback = "";
        self.busy = Some(action.clone());
        self.updated = Instant::now();
        if let Action::Pair(path) = &action {
            let (sender, receiver) = watch::channel(None);
            self.pairing = Some(sender);
            let device = path.clone();
            return Task::run(
                iced::stream::channel(4, async move |mut out| {
                    let result = pair(&device, out.clone(), receiver).await;
                    let _ = out.send(Msg::Finished(action, result.is_ok())).await;
                }),
                |msg| msg,
            );
        }
        dispatch(action, password)
    }

    fn move_slider(&mut self, lamp: bool, value: u8) -> Task<Msg> {
        // Coalesce pointer motion before touching hardware. The overlay follows every frame.
        let index = lamp as usize;
        if lamp {
            self.brightness = value.clamp(if self.panel.is_none() { 30 } else { 3 }, 100);
            if self.panel.is_none() {
                self.remote = self.brightness;
            }
        } else {
            self.volume = value.min(100);
        }
        self.serial[index] += 1;
        self.dragging[index] = true;
        let serial = self.serial[index];
        Task::perform(
            async { tokio::time::sleep(Duration::from_millis(85)).await },
            move |_| Msg::Commit(lamp, serial),
        )
    }

    fn commit(&mut self, lamp: bool, serial: u64) -> Task<Msg> {
        let index = lamp as usize;
        if self.writing[index] || !self.dragging[index] || serial != self.serial[index] {
            return Task::none();
        }
        self.dragging[index] = false;
        self.writing[index] = true;
        let action = if lamp {
            Action::Light(self.panel.clone(), self.brightness)
        } else {
            Action::Sound(self.volume)
        };
        dispatch(action, None)
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Refreshed(snapshot) => {
                if snapshot.time < self.updated || snapshot.tab != self.tab {
                    return Task::none();
                }
                self.updated = snapshot.time;
                self.overview = snapshot.overview.clone();
                if let Some((vol, _)) = self.overview.sound
                    && !self.dragging[0]
                    && !self.writing[0]
                {
                    self.volume = vol.min(100);
                }
                if !self.dragging[1] && !self.writing[1] {
                    self.panel = snapshot.panel.as_ref().map(|(name, _)| name.clone());
                    self.brightness = snapshot
                        .panel
                        .as_ref()
                        .map_or(self.remote, |(_, value)| *value);
                }
                if let Some(detail) = &snapshot.detail {
                    self.detail = detail.clone();
                }
            }
            Msg::Action(action) => return self.run_action(action),
            Msg::Volume(value) => return self.move_slider(false, value),
            Msg::Brightness(value) => return self.move_slider(true, value),
            Msg::Commit(lamp, serial) => return self.commit(lamp, serial),
            Msg::Finished(action, ok) => {
                self.updated = Instant::now();
                if matches!(action, Action::Sound(_) | Action::Light(..)) {
                    let lamp = matches!(action, Action::Light(..));
                    let index = lamp as usize;
                    self.writing[index] = false;
                    if self.dragging[index] {
                        return self.commit(lamp, self.serial[index]);
                    }
                } else {
                    self.busy = None;
                }
                if matches!(action, Action::Pair(_)) {
                    let cancelled = self.pairing.take().is_none();
                    self.code = None;
                    if cancelled {
                        return Task::none();
                    }
                }
                if !ok {
                    self.feedback = match action {
                        Action::Profile(_) => "이 세션에서는 전원 모드를 바꿀 수 없습니다.",
                        Action::Join(..) => "연결하지 못했습니다. 암호와 신호를 확인하세요.",
                        Action::Pair(_) | Action::Blue(..) => {
                            "기기 연결에 실패했습니다. 기기의 상태를 확인하세요."
                        }
                        Action::Light(None, _) => "밝기를 저장하지 못했습니다.",
                        _ => "변경하지 못했습니다. 장치와 권한을 확인하세요.",
                    };
                } else if matches!(action, Action::Network | Action::Fullscreen) {
                    return Task::done(Msg::Close);
                }
                return self.refresh(true);
            }
            Msg::Wifi | Msg::Bluetooth | Msg::Back => {
                self.collapse();
                self.tab = match msg {
                    Msg::Wifi => Tab::Wifi,
                    Msg::Bluetooth => Tab::Bluetooth,
                    _ => Tab::Home,
                };
                return self.refresh(true);
            }
            Msg::PairCode(code, confirm) => {
                if self.pairing.is_some() {
                    self.code = Some((code, confirm));
                }
            }
            Msg::Answer(yes) => {
                if let Some(sender) = &self.pairing {
                    let _ = sender.send(Some(yes));
                }
                if !yes {
                    self.pairing = None;
                }
                self.code = None;
            }
            Msg::Password(secret) => {
                if self.asking.is_some() && !secret.0.contains(['\r', '\n', '\0']) {
                    self.password = secret;
                }
            }
            Msg::Submit => {
                if !self.password.0.is_empty()
                    && let Some(name) = self.asking.clone()
                {
                    return self.run_action(Action::Join(name, true));
                }
            }
            Msg::Cancel => {
                self.asking = None;
                self.confirmation = None;
                self.password = Password::default();
                self.feedback = "";
            }
            Msg::Ignore | Msg::Settings | Msg::Close | Msg::Wallpaper | Msg::Capture => {}
        }
        Task::none()
    }
}

fn dispatch(action: Action, password: Option<Password>) -> Task<Msg> {
    let work = action.clone();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || perform(&work, password.as_ref()))
                .await
                .unwrap_or(false)
        },
        move |ok| Msg::Finished(action.clone(), ok),
    )
}

fn icon(glyph: &'static str, size: u32) -> iced::widget::Text<'static> {
    text(glyph).font(ICON).size(size).center()
}

fn small(glyph: &'static str, title: &'static str, msg: Msg) -> Element<'static, Msg> {
    tooltip(
        button(icon(glyph, 19).width(26))
            .style(button::subtle)
            .padding(5)
            .on_press(msg),
        text(title).size(13),
        tooltip::Position::Bottom,
    )
    .style(container::bordered_box)
    .into()
}

fn tile(glyph: &'static str, name: &'static str, active: bool, msg: Msg) -> Element<'static, Msg> {
    let contents = column![icon(glyph, 24), text(name).size(12)]
        .spacing(4)
        .align_x(Center)
        .width(Fill);
    button(container(contents).center_y(52))
        .on_press(msg)
        .padding(5)
        .width(Fill)
        .style(move |theme, status| {
            let style = if active {
                button::primary(theme, status)
            } else {
                button::subtle(theme, status)
            };
            button::Style {
                border: iced::border::rounded(14),
                ..style
            }
        })
        .into()
}

fn card<'a>(body: impl Into<Element<'a, Msg>>) -> Element<'a, Msg> {
    container(body)
        .style(container::rounded_box)
        .padding(12)
        .width(Fill)
        .into()
}

impl Control {
    pub fn view(&self) -> Element<'_, Msg> {
        let title = match self.tab {
            Tab::Home => "제어센터",
            Tab::Wifi => "와이파이",
            Tab::Bluetooth => "블루투스",
        };
        let mut header = row![].spacing(8).align_y(Center);
        if self.tab != Tab::Home {
            header = header.push(small("󰁍", "뒤로", Msg::Back));
        }
        header = header.push(text(title).size(20).width(Fill));
        if let Some((percent, charging)) = self.overview.battery {
            header = header.push(
                text(if charging {
                    format!("충전 중  {percent}%")
                } else {
                    format!("{percent}%")
                })
                .size(13),
            );
        }
        header = header.push(small("󰅖", "닫기", Msg::Close));
        let mut body = column![header].spacing(12);
        if !self.feedback.is_empty() {
            body = body.push(
                text(self.feedback)
                    .size(13)
                    .style(iced::widget::text::danger),
            );
        }
        if self.tab == Tab::Home {
            body = body.push(self.home());
        } else {
            body = body.push(self.radio());
        }
        container(body)
            .padding(16)
            .width(390)
            .height(600)
            .style(|t: &iced::Theme| container::background(t.palette().background))
            .into()
    }

    fn home(&self) -> Element<'_, Msg> {
        let d = &self.detail;
        let dark = d.dark;
        let mut items = column![
            row![
                tile("󰖩", "와이파이", d.wifi.enabled, Msg::Wifi),
                tile("󰂯", "블루투스", d.blue.enabled, Msg::Bluetooth),
                tile(
                    "󰈀",
                    "유선 연결",
                    self.overview.wired,
                    Msg::Action(Action::Network)
                ),
                tile(
                    if dark { "󰖔" } else { "󰖙" },
                    if dark {
                        "다크 모드"
                    } else {
                        "밝은 모드"
                    },
                    dark,
                    Msg::Action(Action::Theme(!dark))
                ),
            ]
            .spacing(8),
            row![
                tile("󰊓", "전체 화면", false, Msg::Action(Action::Fullscreen)),
                tile("󰄀", "화면 캡처", false, Msg::Capture),
                tile("󰸉", "배경화면", false, Msg::Wallpaper),
                tile("󰒓", "설정", false, Msg::Settings),
            ]
            .spacing(8)
        ]
        .spacing(10);
        let muted = self.overview.sound.is_some_and(|(_, m)| m);
        let sound = self.overview.sound.is_some() && d.sink != "auto_null";
        let mut levels = column![].spacing(12);
        if sound {
            let label = if d.sink == "niri_rdp" {
                "맥에서 나는 소리"
            } else {
                "소리"
            };
            levels = levels
                .push(row![
                    text(label).size(13).width(Fill),
                    text(if muted {
                        "음소거".into()
                    } else {
                        format!("{}%", self.volume)
                    })
                    .size(13)
                ])
                .push(
                    row![
                        small(
                            speaker(muted, self.volume),
                            if muted {
                                "음소거 해제"
                            } else {
                                "음소거"
                            },
                            Msg::Action(Action::Mute)
                        ),
                        slider(0..=100, self.volume, Msg::Volume)
                    ]
                    .spacing(10)
                    .align_y(Center),
                );
        } else {
            levels = levels.push(text("소리 장치 없음").size(13));
        }
        let remote = self.panel.is_none();
        levels = levels
            .push(row![
                text(if remote {
                    "원격 화면 밝기"
                } else {
                    "화면 밝기"
                })
                .size(13)
                .width(Fill),
                text(format!("{}%", self.brightness)).size(13)
            ])
            .push(
                row![
                    icon("󰃠", 21).width(36),
                    slider(
                        (if remote { 30 } else { 3 })..=100,
                        self.brightness,
                        Msg::Brightness
                    )
                ]
                .spacing(10)
                .align_y(Center),
            );
        items = items.push(card(levels));
        if !d.profiles.is_empty() {
            let mut powers = row![icon("󱐋", 18).width(26)].spacing(6).align_y(Center);
            for (id, label) in PROFILES {
                if d.profiles.contains(&id) {
                    let active = id == d.profile;
                    powers = powers.push(
                        button(text(label).center().width(Fill).size(13))
                            .width(Fill)
                            .style(move |t, s| {
                                if active {
                                    button::primary(t, s)
                                } else {
                                    button::subtle(t, s)
                                }
                            })
                            .on_press(Msg::Action(Action::Profile(id))),
                    );
                }
            }
            items = items.push(card(powers));
        }
        if let Some(m) = &d.media {
            let command = |cmd| Msg::Action(Action::Media(m.player.clone(), cmd));
            let mut track = column![text(brief(&m.title, 39)).size(15)].spacing(2);
            if !m.artist.is_empty() {
                track = track.push(text(brief(&m.artist, 42)).size(12));
            }
            let mut music = column![
                row![icon("󰎆", 25), track].spacing(10).align_y(Center),
                container(
                    row![
                        small("󰒮", "이전 곡", command("previous")),
                        small(
                            if m.playing { "󰏤" } else { "󰐊" },
                            if m.playing { "일시정지" } else { "재생" },
                            command("play-pause")
                        ),
                        small("󰒭", "다음 곡", command("next")),
                    ]
                    .spacing(18)
                )
                .center_x(Fill),
            ]
            .spacing(8);
            if let Some(part) = m.progress {
                music = music.push(progress_bar(0.0..=1.0, part).girth(4));
            }
            items = items.push(card(music));
        }
        scrollable(items).width(Fill).height(Fill).into()
    }

    fn radio(&self) -> Element<'_, Msg> {
        let wifi = self.tab == Tab::Wifi;
        let radio = if wifi {
            &self.detail.wifi
        } else {
            &self.detail.blue
        };
        let busy = self.busy.is_some();
        let power = if wifi {
            Action::WifiPower(!radio.enabled)
        } else {
            Action::BluePower(!radio.enabled)
        };
        let scan = if wifi {
            Action::WifiScan
        } else {
            Action::BlueScan
        };
        let mut body = column![
            row![
                button(
                    text(if radio.enabled { "끄기" } else { "켜기" })
                        .center()
                        .size(14)
                        .width(Fill)
                )
                .width(Fill)
                .on_press_maybe(
                    (radio.available && !busy && !radio.blocked).then_some(Msg::Action(power))
                ),
                button(
                    text(if busy {
                        "처리 중…"
                    } else {
                        "다시 찾기"
                    })
                    .center()
                    .size(14)
                    .width(Fill)
                )
                .width(Fill)
                .style(button::subtle)
                .on_press_maybe((!busy && radio.enabled).then_some(Msg::Action(scan)))
            ]
            .spacing(10)
        ]
        .spacing(12);
        let message = if !radio.available {
            "장치를 찾을 수 없습니다."
        } else if radio.blocked {
            "비행기 모드를 해제하세요."
        } else if !radio.enabled {
            "꺼져 있습니다."
        } else if radio.peers.is_empty() {
            "주변 기기를 찾으려면 다시 찾기를 누르세요."
        } else {
            ""
        };
        if !message.is_empty() {
            body = body.push(text(message).size(14));
        }
        if let Some(name) = &self.asking {
            return body
                .push(card(
                    column![
                        text(brief(name, 35)).size(15),
                        text_input("와이파이 암호", &self.password.0)
                            .secure(true)
                            .on_input(|v| Msg::Password(Password(v)))
                            .on_submit(Msg::Submit)
                            .padding(10),
                        row![
                            button("취소").style(button::subtle).on_press(Msg::Cancel),
                            button("연결").on_press_maybe(
                                (!self.password.0.is_empty()).then_some(Msg::Submit)
                            )
                        ]
                        .spacing(10)
                    ]
                    .spacing(10),
                ))
                .into();
        }
        if self.pairing.is_some() {
            let mut prompt = column![].spacing(9);
            let mut buttons = row![
                button("취소")
                    .style(button::subtle)
                    .on_press(Msg::Answer(false))
            ]
            .spacing(10);
            if let Some((code, confirm)) = &self.code {
                prompt = prompt
                    .push(
                        text(if *confirm {
                            "기기에 표시된 번호가 같은지 확인하세요."
                        } else {
                            "기기에서 다음 번호를 입력하세요."
                        })
                        .size(14),
                    )
                    .push(text(code).size(26));
                if *confirm {
                    buttons = buttons.push(button("일치합니다").on_press(Msg::Answer(true)));
                }
            } else {
                prompt = prompt.push(text("기기의 응답을 기다립니다.").size(14));
            }
            return body.push(card(prompt.push(buttons))).into();
        }
        let mut list = column![].spacing(6);
        for peer in &radio.peers {
            let action = if wifi {
                if peer.connected {
                    Action::Disconnect(radio.device.clone())
                } else if peer.enterprise && !peer.saved {
                    Action::Network
                } else {
                    Action::Join(peer.name.clone(), peer.locked && !peer.saved)
                }
            } else if !peer.connected && !peer.saved {
                Action::Pair(format!(
                    "{}/dev_{}",
                    radio.device,
                    peer.address.replace(':', "_")
                ))
            } else {
                Action::Blue(
                    if peer.connected {
                        "disconnect"
                    } else {
                        "connect"
                    },
                    peer.address.clone(),
                )
            };
            let label = if peer.connected {
                "연결 끊기"
            } else if wifi || peer.saved {
                "연결"
            } else {
                "페어링"
            };
            let level = peer.strength.map(|n| format!("{n}%")).unwrap_or_default();
            let symbol = if peer.locked {
                "󰌾"
            } else if wifi {
                "󰖩"
            } else {
                "󰂯"
            };
            let active = peer.connected;
            let entry = button(
                row![
                    icon(symbol, 17),
                    text(brief(&peer.name, 19)).size(14).width(Fill),
                    text(level).size(12),
                    text(label).size(12)
                ]
                .align_y(Center)
                .spacing(8),
            )
            .width(Fill)
            .padding(10)
            .style(move |t, s| {
                if active {
                    button::primary(t, s)
                } else {
                    button::subtle(t, s)
                }
            })
            .on_press_maybe((!busy).then_some(Msg::Action(action)));
            let mut line = row![entry].align_y(Center).spacing(4);
            if !wifi && peer.saved && !active {
                line = line.push(small(
                    "󰆴",
                    "이 기기 잊기",
                    Msg::Action(Action::Blue("remove", peer.address.clone())),
                ));
            }
            list = list.push(line);
        }
        body = body.push(scrollable(list).height(Fill).width(Fill));
        if wifi {
            body = body.push(
                button("네트워크 설정")
                    .style(button::subtle)
                    .on_press(Msg::Action(Action::Network)),
            );
        }
        body.into()
    }
}

// Register only for a pairing initiated here. Never become the default system agent.
use iced::futures::{SinkExt, channel::mpsc};
use tokio::sync::watch;
use zbus::{fdo, message::Header, zvariant::ObjectPath};

struct PairAgent {
    owner: String,
    device: String,
    ui: mpsc::Sender<Msg>,
    answer: watch::Receiver<Option<bool>>,
}

impl PairAgent {
    fn verify(&self, header: &Header<'_>, path: &ObjectPath<'_>) -> fdo::Result<()> {
        if header.sender().map(|name| name.as_str()) == Some(&self.owner)
            && path.as_str() == self.device
        {
            Ok(())
        } else {
            Err(fdo::Error::AccessDenied(
                "Unexpected pairing request".into(),
            ))
        }
    }

    async fn prompt(&self, value: String, confirm: bool) -> fdo::Result<()> {
        let mut answer = self.answer.clone();
        if answer.borrow().is_some() {
            return Err(fdo::Error::AccessDenied("Pairing ended".into()));
        }
        self.ui
            .clone()
            .send(Msg::PairCode(value, confirm))
            .await
            .map_err(|_| fdo::Error::Failed("Closed".into()))?;
        if confirm && (answer.changed().await.is_err() || *answer.borrow() != Some(true)) {
            return Err(fdo::Error::AccessDenied("Pairing rejected".into()));
        }
        Ok(())
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl PairAgent {
    async fn request_confirmation(
        &self,
        #[zbus(header)] header: Header<'_>,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> fdo::Result<()> {
        self.verify(&header, &device)?;
        self.prompt(format!("{passkey:06}"), true).await
    }

    async fn display_passkey(
        &self,
        #[zbus(header)] header: Header<'_>,
        device: ObjectPath<'_>,
        passkey: u32,
        _entered: u16,
    ) -> fdo::Result<()> {
        self.verify(&header, &device)?;
        self.prompt(format!("{passkey:06}"), false).await
    }

    async fn display_pin_code(
        &self,
        #[zbus(header)] header: Header<'_>,
        device: ObjectPath<'_>,
        pincode: String,
    ) -> fdo::Result<()> {
        self.verify(&header, &device)?;
        self.prompt(brief(&pincode, 16), false).await
    }

    fn cancel(&self) {}
    fn release(&self) {}
}

async fn pair(
    path: &str,
    ui: mpsc::Sender<Msg>,
    mut answer: watch::Receiver<Option<bool>>,
) -> zbus::Result<()> {
    let bus = zbus::Connection::system().await?;
    let owner = fdo::DBusProxy::new(&bus)
        .await?
        .get_name_owner("org.bluez".try_into()?)
        .await?;
    let agent = PairAgent {
        owner: owner.to_string(),
        device: path.into(),
        ui,
        answer: answer.clone(),
    };
    let endpoint = ObjectPath::try_from("/org/niri/desktop/Pairing")?;
    bus.object_server().at(endpoint.clone(), agent).await?;
    let manager =
        zbus::Proxy::new(&bus, "org.bluez", "/org/bluez", "org.bluez.AgentManager1").await?;
    let device = zbus::Proxy::new(&bus, "org.bluez", path, "org.bluez.Device1").await?;
    manager
        .call_method("RegisterAgent", &(&endpoint, "DisplayYesNo"))
        .await?;
    let result = tokio::select! {
        _ = answer.wait_for(|reply| *reply == Some(false)) => None,
        _ = tokio::time::sleep(Duration::from_secs(35)) => None,
        result = device.call_method("Pair", &()) => Some(result),
    };
    if result.is_none() {
        let _ = device.call_method("CancelPairing", &()).await;
    }
    let _ = manager.call_method("UnregisterAgent", &endpoint).await;
    result.ok_or_else(|| zbus::Error::Failure("Pairing cancelled".into()))??;
    if !device
        .get_property::<bool>("Connected")
        .await
        .unwrap_or(false)
    {
        device.call_method("Connect", &()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_network_name() {
        assert_eq!(
            fields(r"*:Cafe\:west\\5:89:WPA2"),
            ["*", r"Cafe:west\5", "89", "WPA2"]
        );
    }

    #[test]
    fn choose_playing_then_previous() {
        let tracks = "Paused|first|Title||0|0\nPlaying|second|Song|Artist|30|90\nPlaying|third|Other||140|100".replace('|', "\x1f");
        assert_eq!(media(&tracks, "first").unwrap().player, "second");
        let selected = media(&tracks, "third").unwrap();
        assert_eq!(selected.player, "third");
        assert_eq!(selected.progress, Some(1.0));
    }

    #[test]
    fn dismiss_discards_secrets_and_pairing() {
        let mut c = Control::new();
        c.asking = Some("test".into());
        c.password = Password("private".into());
        let (tx, rx) = watch::channel(None);
        c.pairing = Some(tx);
        assert!(!format!("{:?}", Msg::Password(c.password.clone())).contains("private"));
        c.collapse();
        assert_eq!(*rx.borrow(), Some(false));
        assert!(c.password.0.is_empty() && c.asking.is_none());
    }

    #[test]
    fn remote_light_and_confirmation() {
        let mut c = Control::new();
        c.overview.wireless = true;
        let _ = c.update(Msg::Action(Action::WifiPower(false)));
        assert!(c.confirmation.is_some() && c.busy.is_none());
        let _ = c.update(Msg::Brightness(0));
        assert_eq!(c.dim(), 0.7);
        c.panel = Some("panel".into());
        assert_eq!(c.dim(), 0.0);
    }

    #[test]
    fn views_without_devices() {
        let mut c = Control::new();
        for tab in [Tab::Home, Tab::Wifi, Tab::Bluetooth] {
            c.tab = tab;
            let _ = c.view();
        }
    }
}
