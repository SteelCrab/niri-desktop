//! Quick settings: network, Bluetooth, sound, brightness, power and the current song.
//! A watcher per subject turns system events into `News`; views only read what arrived.
use crate::ui::{self, g};
use iced::{
    Alignment::{Center, End},
    Element, Fill, Subscription, Task, Theme,
    futures::{SinkExt, Stream, StreamExt, channel::mpsc, future::join_all, stream::select_all},
    keyboard::{self, Key, key::Named},
    mouse,
    widget::{
        self, button, canvas, column, container, image::Handle, mouse_area, row, slider, space,
        stack, text, text_input, toggler, tooltip::Position,
    },
};
use serde_json::Value as Json;
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    fmt, fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{Notify, OnceCell, watch},
    time::{sleep, timeout},
};
use zbus::{
    Connection, MatchRule, Message, MessageStream,
    message::{Header, Type},
    zvariant::{DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

/// Glyphs only this panel needs; the shared ones are in `ui::g`.
mod glyph {
    pub const SIGNAL_NONE: &str = "\u{f092f}";
    pub const SIGNAL_OFF: &str = "\u{f092e}";
    pub const SIGNAL_LIMITED: &str = "\u{f0929}";
    pub const SIGNAL_DEAD: &str = "\u{f092b}";
    pub const OFFLINE: &str = "\u{f0c9c}";
    pub const BLUETOOTH_BUSY: &str = "\u{f00b1}";
    pub const BLUETOOTH_OFF: &str = "\u{f00b2}";
    pub const DAY: &str = "\u{f05a8}";
    pub const LEAF: &str = "\u{f032a}";
    pub const SCALES: &str = "\u{f05d1}";
    pub const ROCKET: &str = "\u{f0463}";

    /// The kind BlueZ reports for a device.
    pub fn device(kind: &str) -> &'static str {
        match kind {
            "audio-headset" => "\u{f02ce}",
            "audio-headphones" => "\u{f02cb}",
            "audio-card" => "\u{f04c3}",
            "input-keyboard" => "\u{f030c}",
            "input-mouse" => "\u{f037d}",
            "input-gaming" => "\u{f0297}",
            "input-tablet" => "\u{f04f7}",
            "phone" => "\u{f011c}",
            "computer" => "\u{f0322}",
            "camera-photo" => "\u{f0100}",
            "camera-video" => "\u{f0567}",
            "printer" => "\u{f042a}",
            "video-display" => "\u{f0379}",
            "multimedia-player" => "\u{f075a}",
            _ => "\u{f00af}",
        }
    }
}

const IFACE: &str = "org.gnome.desktop.interface";
const SINK: &str = "@DEFAULT_AUDIO_SINK@";
const PROFILES: [(&str, &str, &str); 3] = [
    ("power-saver", "절전", glyph::LEAF),
    ("balanced", "균형", glyph::SCALES),
    ("performance", "고성능", glyph::ROCKET),
];
/// The panel without its padding.
const WIDE: f32 = 328.;
const PASSWORD: &str = "wifi-password";
const LIST: &str = "control-list";
/// Percent per wheel notch.
const STEP: f32 = 5.;

// ---- what the panel knows -----------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Home,
    Wifi,
    Bluetooth,
}
/// What the person is looking at, so that nothing searches or hurries for nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Look {
    open: bool,
    settings: bool,
    tab: Tab,
    /// Counts presses of the search button.
    scan: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Net {
    wired: Option<Wire>,
    wifi: Option<Wifi>,
}
#[derive(Debug, Clone, Default, PartialEq)]
struct Wire {
    on: bool,
    ip: String,
}
#[derive(Debug, Clone, Default, PartialEq)]
struct Wifi {
    /// Empty when a chip is fitted but does not answer.
    device: String,
    on: bool,
    blocked: bool,
    joining: bool,
    /// The connected network.
    name: String,
    strength: u8,
    ip: String,
    around: Vec<Spot>,
}
#[derive(Clone, PartialEq)]
pub struct Spot {
    name: String,
    /// The name as it was sent; old routers do not use UTF-8.
    raw: Vec<u8>,
    path: String,
    strength: u8,
    lock: Lock,
    /// The stored connection.
    saved: Option<String>,
    now: bool,
}
// Network names stay out of event diagnostics.
impl fmt::Debug for Spot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spot").finish_non_exhaustive()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lock {
    Open,
    Key,
    /// Company accounts and WEP need the connection editor.
    Other,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Blue {
    /// Empty when the hardware exists but BlueZ does not offer it.
    adapter: String,
    on: bool,
    blocked: bool,
    gears: Vec<Gear>,
}
#[derive(Debug, Clone, Default, PartialEq)]
struct Gear {
    path: String,
    name: String,
    kind: String,
    paired: bool,
    on: bool,
    battery: Option<u8>,
    near: i16,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Power {
    battery: Option<Battery>,
    profiles: Vec<&'static str>,
    profile: String,
}
#[derive(Debug, Clone, Copy, PartialEq)]
struct Battery {
    charge: u8,
    state: Charge,
    /// Until empty or full; 0 when nobody knows.
    minutes: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Charge {
    Filling,
    Draining,
    Full,
    Plugged,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    level: u8,
    muted: bool,
    /// Where it comes out; empty when there is no real device.
    name: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Media {
    playing: bool,
    /// Bus name of the player.
    player: String,
    title: String,
    artist: String,
    /// Thousandths of the song.
    part: Option<u16>,
    cover: Option<PathBuf>,
    art: Option<Handle>,
    back: bool,
    next: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub enum News {
    Net(Net),
    Blue(Option<Blue>),
    Power(Power),
    Sound(Option<Sound>),
    Media(Option<Media>),
    /// The laptop's own screen, when it is lit.
    Light(Option<(String, u8)>),
}

/// The bar has room for a dot and three arcs. The panel uses the same signal
/// thresholds for its font icons, including secured networks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WifiSignal {
    Off,
    Disconnected,
    Limited,
    Connected(u8),
}

impl<M> canvas::Program<M> for WifiSignal {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        theme: &Theme,
        bounds: iced::Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        use iced::{Color, Point, Radians};
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        // Repaint the whole slot when an arc or a status mark disappears.
        frame.fill_rectangle(Point::ORIGIN, bounds.size(), Color::TRANSPARENT);
        let t = ui::Tone::of(theme);
        let dim = ui::mix(t.bg, t.strong, if t.light { 0.25 } else { 0.28 });
        let lit = match *self {
            Self::Connected(strength) => 1 + g::signal_arcs(strength),
            Self::Limited => 4,
            Self::Off | Self::Disconnected => 0,
        };
        let color = |index| match lit {
            0 => t.faint,
            _ if index < lit => t.strong,
            _ => dim,
        };
        let pen = |width, color| {
            canvas::Stroke::default()
                .with_width(width)
                .with_color(color)
                .with_line_cap(canvas::LineCap::Round)
        };
        let center = Point::new(9., 13.4);
        if *self != Self::Disconnected {
            frame.fill(&canvas::Path::circle(center, 1.53), color(0));
        }
        for (i, radius) in [4.45, 7.95, 11.45].into_iter().enumerate() {
            if i == 0 && *self == Self::Disconnected {
                continue;
            }
            let arc = canvas::Path::new(|p| {
                p.arc(canvas::path::Arc {
                    center,
                    radius,
                    start_angle: Radians(-2.34),
                    end_angle: Radians(-0.80159),
                });
            });
            frame.stroke(&arc, pen(1.93, color(i + 1)));
        }

        let mut line =
            |a, b, width, color| frame.stroke(&canvas::Path::line(a, b), pen(width, color));
        match self {
            Self::Off => {
                let (a, b) = (Point::new(2.6, 1.6), Point::new(15.4, 14.4));
                line(a, b, 4.3, t.bg);
                line(a, b, 1.75, t.dim);
            }
            Self::Disconnected => {
                for (width, ink) in [(4., t.bg), (1.65, t.dim)] {
                    line(Point::new(7., 10.), Point::new(11., 14.), width, ink);
                    line(Point::new(11., 10.), Point::new(7., 14.), width, ink);
                }
            }
            Self::Limited => {
                let top = Point::new(15.7, 8.7);
                line(top, Point::new(15.7, 14.3), 4.5, t.bg);
                line(top, Point::new(15.7, 11.4), 1.9, t.warn);
                frame.fill(&canvas::Path::circle(Point::new(15.7, 14.2), 1.05), t.warn);
            }
            Self::Connected(_) => {}
        }
        vec![frame.into_geometry()]
    }
}

impl Wifi {
    fn signal(&self) -> WifiSignal {
        match self {
            _ if !self.on => WifiSignal::Off,
            _ if self.name.is_empty() => WifiSignal::Disconnected,
            _ if self.ip.is_empty() => WifiSignal::Limited,
            _ => WifiSignal::Connected(self.strength),
        }
    }
    fn glyph(&self) -> &'static str {
        match self.signal() {
            _ if self.device.is_empty() => glyph::SIGNAL_DEAD,
            WifiSignal::Off => glyph::SIGNAL_OFF,
            WifiSignal::Disconnected => glyph::SIGNAL_NONE,
            WifiSignal::Limited => glyph::SIGNAL_LIMITED,
            WifiSignal::Connected(strength) => g::signal(strength, false),
        }
    }
    fn words(&self) -> String {
        match self {
            _ if self.device.is_empty() => "와이파이 응답 없음".into(),
            _ if !self.on => "와이파이 꺼짐".into(),
            _ if self.joining => "와이파이 연결 중".into(),
            _ if self.name.is_empty() => "와이파이 연결 안 됨".into(),
            _ if self.ip.is_empty() => format!("{}, 주소 없음", self.name),
            _ => format!("{} {}%, {}", self.name, self.strength, self.ip),
        }
    }
}
impl Wire {
    fn words(&self) -> String {
        if self.on {
            format!(
                "유선 {}",
                if self.ip.is_empty() {
                    "연결됨"
                } else {
                    &self.ip
                }
            )
        } else {
            "유선 연결 안 됨".into()
        }
    }
}
impl Blue {
    fn tied(&self) -> impl Iterator<Item = &Gear> {
        self.gears.iter().filter(|d| d.on)
    }
    fn glyph(&self) -> &'static str {
        if !self.on {
            glyph::BLUETOOTH_OFF
        } else if self.tied().next().is_some() {
            glyph::BLUETOOTH_BUSY
        } else {
            g::BLUETOOTH
        }
    }
    fn words(&self) -> String {
        let names: Vec<_> = self
            .tied()
            .map(|d| match d.battery {
                Some(n) => format!("{} {n}%", d.name),
                None => d.name.clone(),
            })
            .collect();
        match self {
            _ if !self.on => "블루투스 꺼짐".into(),
            _ if names.is_empty() => "블루투스".into(),
            _ => names.join(", "),
        }
    }
}
impl Battery {
    fn level(self) -> Level {
        match self.charge {
            _ if self.state != Charge::Draining => Level::Fine,
            0..=15 => Level::Empty,
            16..=30 => Level::Low,
            _ => Level::Fine,
        }
    }
    /// "3시간 10분 남음"; empty when there is nothing to add to the percentage.
    fn outlook(self) -> String {
        let span = match (self.minutes / 60, self.minutes % 60) {
            (0, 0) => String::new(),
            (0, m) => format!("{m}분"),
            (h, 0) => format!("{h}시간"),
            (h, m) => format!("{h}시간 {m}분"),
        };
        match self.state {
            Charge::Filling if span.is_empty() => "충전 중".into(),
            Charge::Filling => format!("완충까지 {span}"),
            Charge::Draining if span.is_empty() => span,
            Charge::Draining => format!("{span} 남음"),
            Charge::Full => "완충됨".into(),
            Charge::Plugged => "전원에 연결됨".into(),
        }
    }
    fn words(self) -> String {
        let more = self.outlook();
        let sep = if more.is_empty() { "" } else { ", " };
        format!("배터리 {}%{sep}{more}", self.charge)
    }
}

// ---- messages -------------------------------------------------------------------
// Neither iced's message debugger nor a command line should ever contain a password.
#[derive(Default, Clone)]
pub struct Password(String);
impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[비공개]")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Theme(bool),
    Mute,
    Sound(u8),
    Light(Option<String>, u8),
    Profile(&'static str),
    /// A player and the MPRIS method to call.
    Media(String, &'static str),
    /// The system's connection editor.
    Network,
    WifiPower(bool),
    Leave(String),
    Join(String, Spot),
    BluePower(String, bool),
    Pair(String),
    Tie(String),
    Untie(String),
    Forget(String, String),
}
const NET: usize = 0;
const BLUE: usize = 1;
impl Action {
    /// Work on one radio waits for the work before it. Everything else is independent.
    fn slot(&self) -> Option<usize> {
        match self {
            Self::WifiPower(_) | Self::Leave(_) | Self::Join(..) => Some(NET),
            Self::BluePower(..)
            | Self::Pair(_)
            | Self::Tie(_)
            | Self::Untie(_)
            | Self::Forget(..) => Some(BLUE),
            _ => None,
        }
    }
    /// The row it belongs to.
    fn target(&self) -> &str {
        match self {
            Self::Join(_, spot) => &spot.name,
            Self::Pair(path) | Self::Tie(path) | Self::Untie(path) | Self::Forget(_, path) => path,
            _ => "",
        }
    }
    /// The same request, even if the signal changed in the meantime.
    fn same(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
            && self.target() == other.target()
    }
}
/// What went wrong, in words the person can act on.
type Outcome = Result<(), &'static str>;
const WRONG: &str = "암호가 맞지 않습니다";
const DENIED: &str = "이 접속에서는 바꿀 수 없습니다";
const BLOCKED: &str = "비행기 모드를 끄세요";
const FAILED: &str = "바꾸지 못했습니다";
const NO_LINK: &str = "연결하지 못했습니다";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Fine,
    Off,
    Low,
    Empty,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarIcon {
    Glyph(&'static str, Level),
    Wifi(WifiSignal),
}
pub struct Status {
    icons: Vec<BarIcon>,
    battery: Option<Battery>,
    /// One line per icon, shown while the pointer rests on the button.
    pub words: String,
    /// Playing, title and artist, and what a click sends.
    pub media: Option<(bool, String, Msg)>,
}

impl Status {
    pub fn icons<'a, M: 'a>(&self, percentage: bool) -> Element<'a, M> {
        let mut icons = row![].spacing(7).align_y(Center);
        for &icon in &self.icons {
            icons = match icon {
                BarIcon::Wifi(signal) => icons.push(canvas(signal).width(18).height(16)),
                BarIcon::Glyph(glyph, level) => {
                    icons.push(ui::icon(glyph, 16.).width(18).style(match level {
                        Level::Fine => ui::strong,
                        Level::Off => ui::faint,
                        Level::Low => ui::warn,
                        Level::Empty => ui::bad,
                    }))
                }
            };
        }
        if let Some(battery) = self.battery {
            if percentage {
                // Keep the same slot: 4 + 27 + 5 = 7 + 18 + 11.
                return container(row![icons, battery.icon(true)].spacing(4).align_y(Center))
                    .padding(iced::padding::left(11).right(5))
                    .into();
            }
            icons = icons.push(battery.icon(false));
        }
        container(icons).padding([0, 11]).into()
    }
}

impl Battery {
    /// The terminal stays green while plugged in, even when charge is paused.
    fn colors(self, t: ui::Tone) -> (iced::Color, iced::Color) {
        let power = if t.light {
            iced::Color::from_rgb8(8, 113, 78)
        } else {
            iced::Color::from_rgb8(105, 230, 174)
        };
        let level = match self.level() {
            Level::Empty => t.bad,
            Level::Low => t.warn,
            _ => t.strong,
        };
        match self.state {
            Charge::Filling => (power, power),
            Charge::Draining => (level, level),
            Charge::Plugged | Charge::Full => (level, power),
        }
    }

    fn icon<'a, M: 'a>(self, percentage: bool) -> Element<'a, M> {
        let (width, height, tip, radius) = if percentage {
            (24., 14, 6, 3)
        } else {
            (15., 10, 4, 2)
        };
        let label = percentage.then(|| {
            text(format!("{}%", self.charge))
                .font(iced::Font {
                    weight: iced::font::Weight::Bold,
                    ..ui::SANS
                })
                .size(if self.charge == 100 { 8. } else { 9.5 })
                .wrapping(text::Wrapping::None)
                .line_height(1.)
        });
        let body = container(label)
            .center_x(width)
            .center_y(height)
            .padding(iced::padding::bottom(1))
            .style(move |theme| {
                let t = ui::Tone::of(theme);
                let (color, _) = self.colors(t);
                // Keep the digits legible on both sides of the fill boundary.
                let fill = if percentage {
                    ui::mix(t.bg, color, if t.light { 0.44 } else { 0.35 })
                } else {
                    color
                };
                let background = match self.charge {
                    0 => t.bg.into(),
                    100 => fill.into(),
                    n => {
                        // Leave a visible pixel at either extreme inside the 1px border.
                        let inner = width - 2.;
                        let filled = (inner * f32::from(n) / 100.).clamp(1., inner - 1.);
                        let edge = (1. + filled) / width;
                        iced::gradient::Linear::new(iced::Degrees(90.))
                            .add_stop(edge - 0.001, fill)
                            .add_stop(edge + 0.001, t.bg)
                            .into()
                    }
                };
                container::Style {
                    background: Some(background),
                    text_color: Some(t.strong),
                    border: iced::border::rounded(radius)
                        .width(1)
                        .color(ui::mix(t.bg, color, 0.82)),
                    ..Default::default()
                }
            });
        let terminal =
            container(space().width(2).height(tip)).style(move |theme| container::Style {
                background: Some(self.colors(ui::Tone::of(theme)).1.into()),
                border: iced::border::rounded(1),
                ..Default::default()
            });
        row![body, terminal].spacing(1).align_y(Center).into()
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    Settings,
    Lock,
    /// The wheel over the bar button; up is louder.
    Wheel(mouse::ScrollDelta),
    Close,
    Wallpaper,
    Capture,
    Wifi,
    Bluetooth,
    Back,
    Scan,
    /// The search indicator has turned long enough.
    Scanned(u32),
    Volume(u8),
    Brightness(u8),
    /// The wheel over a slider; true is the brightness.
    Roll(bool, mouse::ScrollDelta),
    /// A slider may follow the system again.
    Settle(bool, u64),
    /// Skip or pause whatever is playing: an MPRIS method.
    Track(&'static str),
    Action(Action),
    Password(Password),
    Submit,
    Cancel,
    PairCode(String, bool),
    Answer(bool),
    News(Box<News>),
    Finished(Action, Outcome),
    Key(Step),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
    Press,
    Less,
    More,
}

// ---- asking the system -----------------------------------------------------------
async fn command(args: &[&str], input: Option<&[u8]>, limit: u64) -> Option<Vec<u8>> {
    let mut child = Command::new(args[0])
        .args(&args[1..])
        .env("LC_ALL", "C.UTF-8")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    if let (Some(bytes), Some(mut pipe)) = (input, child.stdin.take()) {
        pipe.write_all(bytes).await.ok()?;
    }
    let out = timeout(Duration::from_millis(limit), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    out.status.success().then_some(out.stdout)
}
async fn query(args: &[&str]) -> String {
    let out = command(args, None, 1500).await.unwrap_or_default();
    String::from_utf8_lossy(&out).trim_end().to_owned()
}
async fn execute(args: &[&str]) -> Outcome {
    command(args, None, 5000).await.map(drop).ok_or(FAILED)
}
fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}
fn entries(folder: &str) -> Vec<PathBuf> {
    let mut all: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect();
    all.sort();
    all
}

type Props = HashMap<String, OwnedValue>;
/// An object manager's answer: path, interface, properties.
type Tree = HashMap<OwnedObjectPath, HashMap<String, Props>>;

/// One connection for everything: BlueZ stops searching when its caller hangs up.
async fn system() -> zbus::Result<Connection> {
    static BUS: OnceCell<Connection> = OnceCell::const_new();
    BUS.get_or_try_init(Connection::system).await.cloned()
}
async fn session() -> zbus::Result<Connection> {
    static BUS: OnceCell<Connection> = OnceCell::const_new();
    BUS.get_or_try_init(Connection::session).await.cloned()
}
/// A service and, for the calls below, the object and interface.
type Place<'a> = (&'a str, &'a str, &'a str);
async fn call<B>(
    bus: &Connection,
    (name, path, interface): Place<'_>,
    method: &str,
    body: &B,
    limit: u64,
) -> zbus::Result<Message>
where
    B: serde::Serialize + DynamicType,
{
    timeout(
        Duration::from_millis(limit),
        bus.call_method(Some(name), path, Some(interface), method, body),
    )
    .await
    .map_err(|_| zbus::Error::Failure("timeout".into()))?
}
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
async fn set(
    bus: &Connection,
    (name, path, interface): Place<'_>,
    key: &str,
    value: impl Into<Value<'_>>,
) -> zbus::Result<()> {
    let body = (interface, key, value.into());
    call(bus, (name, path, PROPERTIES), "Set", &body, 5000)
        .await
        .map(drop)
}
async fn all(
    bus: &Connection,
    (name, path, interface): Place<'_>,
    limit: u64,
) -> zbus::Result<Props> {
    let reply = call(bus, (name, path, PROPERTIES), "GetAll", &interface, limit).await?;
    reply.body().deserialize()
}
async fn objects(bus: &Connection, name: &str, path: &str) -> zbus::Result<Tree> {
    let place = (name, path, "org.freedesktop.DBus.ObjectManager");
    let reply = call(bus, place, "GetManagedObjects", &(), 3000).await?;
    reply.body().deserialize()
}
fn get<T: TryFrom<Value<'static>>>(props: &Props, key: &str) -> Option<T> {
    T::try_from(Value::from(props.get(key)?.clone())).ok()
}
fn explain(e: &zbus::Error, words: &'static str) -> &'static str {
    let kind = kind(e);
    if ["PermissionDenied", "NotAuthorized", "AccessDenied"]
        .iter()
        .any(|k| kind.contains(k))
    {
        DENIED
    } else if kind.ends_with("Blocked") {
        BLOCKED
    } else {
        words
    }
}
fn kind(e: &zbus::Error) -> &str {
    match e {
        zbus::Error::MethodError(name, ..) => name.as_str(),
        _ => "",
    }
}

// ---- network ---------------------------------------------------------------------
const NM: &str = "org.freedesktop.NetworkManager";
const NM_ROOT: &str = "/org/freedesktop/NetworkManager";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_SPOT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NM_ADDRESS: &str = "org.freedesktop.NetworkManager.IP4Config";
const NM_ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_SAVED: &str = "org.freedesktop.NetworkManager.Settings.Connection";

/// Coarse enough that a list does not reorder on every breath of the signal.
fn steps(strength: u8) -> u8 {
    strength / 20 * 20 + 10
}
fn lock(spot: &Props) -> Lock {
    let flag = |key| get::<u32>(spot, key).unwrap_or(0);
    let how = flag("WpaFlags") | flag("RsnFlags");
    if how & 0x500 != 0 {
        Lock::Key
    } else if how & 0x2200 != 0 || how == 0 && flag("Flags") & 1 != 0 {
        Lock::Other
    } else {
        Lock::Open
    }
}
/// `saved` leads from a network's raw name to its stored connection, `spelled` to its text.
fn parse_net(
    tree: &Tree,
    saved: &HashMap<Vec<u8>, String>,
    spelled: &HashMap<Vec<u8>, String>,
) -> Option<Net> {
    let part = |path: Option<OwnedObjectPath>, side: &str| tree.get(&path?)?.get(side);
    let spell = |raw: &[u8]| {
        spelled
            .get(raw)
            .cloned()
            .unwrap_or_else(|| String::from_utf8_lossy(raw).trim_matches('\0').to_owned())
    };
    let top = tree.values().find_map(|sides| sides.get(NM))?;
    let mut net = Net::default();
    let mut devices: Vec<_> = tree
        .iter()
        .filter_map(|(path, sides)| Some((path.to_string(), sides, sides.get(NM_DEVICE)?)))
        .filter(|(_, _, d)| get(d, "Real") != Some(false))
        .collect();
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, sides, d) in devices {
        let state = get::<u32>(d, "State").unwrap_or(0);
        let up = state == 100;
        let ip = part(get(d, "Ip4Config"), NM_ADDRESS)
            .filter(|_| up)
            .and_then(|c| get::<Vec<Props>>(c, "AddressData"))
            .and_then(|a| get(a.first()?, "address"))
            .unwrap_or_default();
        match get::<u32>(d, "DeviceType") {
            Some(1) if net.wired.as_ref().is_none_or(|w| !w.on) => {
                net.wired = Some(Wire { on: up, ip });
            }
            Some(2) if net.wifi.is_none() => {
                let Some(radio) = sides.get(NM_WIRELESS) else {
                    continue;
                };
                let free = get(top, "WirelessHardwareEnabled").unwrap_or(true);
                let now = part(get(radio, "ActiveAccessPoint"), NM_SPOT).filter(|_| up);
                let raw = now.and_then(|a| get::<Vec<u8>>(a, "Ssid"));
                let mut around: BTreeMap<Vec<u8>, Spot> = BTreeMap::new();
                for path in get::<Vec<OwnedObjectPath>>(radio, "AccessPoints").unwrap_or_default() {
                    let Some(spot) = part(Some(path.clone()), NM_SPOT) else {
                        continue;
                    };
                    let name = get::<Vec<u8>>(spot, "Ssid").unwrap_or_default();
                    let strength = get::<u8>(spot, "Strength").unwrap_or(0);
                    if spell(&name).is_empty()
                        || around.get(&name).is_some_and(|s| s.strength >= strength)
                    {
                        continue;
                    }
                    let entry = Spot {
                        name: spell(&name),
                        path: path.to_string(),
                        strength,
                        lock: lock(spot),
                        saved: saved.get(&name).cloned(),
                        now: raw.as_ref() == Some(&name),
                        raw: name.clone(),
                    };
                    around.insert(name, entry);
                }
                let mut around: Vec<_> = around.into_values().collect();
                for spot in &mut around {
                    spot.strength = steps(spot.strength);
                }
                around.sort_by_key(|s| {
                    (
                        !s.now,
                        s.saved.is_none(),
                        Reverse(s.strength),
                        s.name.clone(),
                    )
                });
                net.wifi = Some(Wifi {
                    device: path,
                    on: free && get(top, "WirelessEnabled").unwrap_or(false),
                    blocked: !free,
                    joining: (40..100).contains(&state),
                    name: raw.as_deref().map(spell).unwrap_or_default(),
                    strength: now.and_then(|a| get(a, "Strength")).unwrap_or(0),
                    ip,
                    around,
                });
            }
            _ => {}
        }
    }
    Some(net)
}
/// Without NetworkManager at least the cable is known.
fn bare_net() -> Net {
    let wired = entries("/sys/class/net").iter().any(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        (name.starts_with("en") || name.starts_with("eth")) && read(path.join("operstate")) == "up"
    });
    Net {
        wired: wired.then(|| Wire {
            on: true,
            ip: String::new(),
        }),
        wifi: None,
    }
}
/// A wireless chip on the PCI bus. Without a network device it has stopped answering.
fn chip() -> bool {
    entries("/sys/bus/pci/devices")
        .iter()
        .any(|d| read(d.join("class")).starts_with("0x0280"))
}
/// Old Korean routers send their name in EUC-KR.
async fn spell(raw: &[u8]) -> Option<String> {
    let text = command(&["iconv", "-f", "CP949", "-t", "UTF-8"], Some(raw), 1000).await?;
    Some(String::from_utf8(text).ok()?.trim_matches('\0').to_owned())
}

#[derive(Default)]
struct NetWatch {
    /// Raw name and last use of each stored connection, by path, file and version.
    stored: HashMap<(String, String, u64), (Vec<u8>, u64)>,
    spelled: HashMap<Vec<u8>, String>,
    scanned: Option<Instant>,
    asked: u32,
}
impl NetWatch {
    async fn learn(&mut self, bus: &Connection, tree: &Tree) -> HashMap<Vec<u8>, String> {
        let mut newest: HashMap<Vec<u8>, (String, u64)> = HashMap::new();
        for (path, sides) in tree {
            let Some(c) = sides.get(NM_SAVED) else {
                continue;
            };
            // After a restart the same path can be another connection.
            let key = (
                path.to_string(),
                get(c, "Filename").unwrap_or_default(),
                get(c, "VersionId").unwrap_or_default(),
            );
            if !self.stored.contains_key(&key) {
                let place = (NM, path.as_str(), NM_SAVED);
                let Ok(reply) = call(bus, place, "GetSettings", &(), 1500).await else {
                    continue;
                };
                let Ok(parts) = reply.body().deserialize::<HashMap<String, Props>>() else {
                    continue;
                };
                let of = |part: &str| parts.get(part);
                let name = of("802-11-wireless").and_then(|p| get(p, "ssid"));
                let used = of("connection").and_then(|p| get(p, "timestamp"));
                self.stored.insert(
                    key.clone(),
                    (name.unwrap_or_default(), used.unwrap_or_default()),
                );
            }
            let (name, used) = &self.stored[&key];
            if !name.is_empty() && newest.get(name).is_none_or(|(_, t)| used > t) {
                newest.insert(name.clone(), (key.0, *used));
            }
        }
        for name in tree
            .values()
            .filter_map(|sides| get::<Vec<u8>>(sides.get(NM_SPOT)?, "Ssid"))
        {
            if std::str::from_utf8(&name).is_err()
                && !self.spelled.contains_key(&name)
                && let Some(text) = spell(&name).await
            {
                self.spelled.insert(name, text);
            }
        }
        newest.into_iter().map(|(k, (path, _))| (k, path)).collect()
    }
    async fn look_around(&mut self, look: Look) -> Option<Net> {
        let bus = system().await.ok()?;
        let tree = objects(&bus, NM, "/org/freedesktop").await.ok()?;
        let saved = if look.open {
            self.learn(&bus, &tree).await
        } else {
            HashMap::new()
        };
        let mut net = parse_net(&tree, &saved, &self.spelled)?;
        match &mut net.wifi {
            None => net.wifi = chip().then(Wifi::default),
            Some(w) => {
                let due = self.asked != look.scan
                    || self
                        .scanned
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(12));
                if look.open && look.tab == Tab::Wifi && w.on && due {
                    (self.asked, self.scanned) = (look.scan, Some(Instant::now()));
                    // NetworkManager refuses a search right after another one; that is fine.
                    let place = (NM, w.device.as_str(), NM_WIRELESS);
                    let none = (HashMap::<&str, Value>::new(),);
                    let _ = call(&bus, place, "RequestScan", &none, 1000).await;
                }
                if !look.open {
                    w.around.clear();
                }
            }
        }
        Some(net)
    }
}

async fn join(device: &str, spot: &Spot, secret: Option<&str>) -> Outcome {
    let bus = system().await.map_err(|_| NO_LINK)?;
    let link = zbus::Proxy::new(&bus, NM, device, NM_DEVICE)
        .await
        .map_err(|_| NO_LINK)?;
    // The reason is readable for about a millisecond, so listen before starting.
    let mut changes = link
        .receive_signal("StateChanged")
        .await
        .map_err(|_| NO_LINK)?;
    let (added, active) = start(&bus, device, spot, secret).await.map_err(|e| {
        // Shorter than eight letters.
        if secret.is_some() && kind(&e).contains("InvalidProperty") {
            WRONG
        } else {
            explain(&e, NO_LINK)
        }
    })?;
    let mut why = 0;
    let reason = |m: Message| {
        m.body()
            .deserialize::<(u32, u32, u32)>()
            .map_or(0, |(_, _, why)| why)
    };
    let end = Instant::now() + Duration::from_secs(35);
    let mut pulse = tokio::time::interval(Duration::from_millis(300));
    while Instant::now() < end {
        tokio::select! {
            Some(m) = changes.next() => why = Some(reason(m)).filter(|r| *r > 0).unwrap_or(why),
            _ = pulse.tick() => {
                let now = all(&bus, (NM, active.as_str(), NM_ACTIVE), 2000).await;
                match now.ok().and_then(|p| get::<u32>(&p, "State")) {
                    Some(2) => return Ok(()),
                    Some(0 | 1) => {}
                    _ => break,
                }
            }
        }
    }
    while let Ok(Some(m)) = timeout(Duration::from_millis(200), changes.next()).await {
        why = Some(reason(m)).filter(|r| *r > 0).unwrap_or(why);
    }
    if let Some(path) = added {
        // Never keep a wrong password.
        let _ = call(&bus, (NM, path.as_str(), NM_SAVED), "Delete", &(), 2000).await;
    }
    Err(match why {
        7..=11 if spot.lock == Lock::Key => WRONG,
        53 => "신호를 찾지 못했습니다",
        _ => NO_LINK,
    })
}
/// The connection that was created, if any, and the one being activated.
async fn start(
    bus: &Connection,
    device: &str,
    spot: &Spot,
    secret: Option<&str>,
) -> zbus::Result<(Option<OwnedObjectPath>, OwnedObjectPath)> {
    let root = (NM, NM_ROOT, NM);
    let (device, place) = (
        ObjectPath::try_from(device)?,
        ObjectPath::try_from(spot.path.as_str())?,
    );
    if let Some(saved) = &spot.saved {
        if let Some(secret) = secret {
            let here = (NM, saved.as_str(), NM_SAVED);
            let reply = call(bus, here, "GetSettings", &(), 3000).await?;
            let mut parts: HashMap<String, Props> = reply.body().deserialize()?;
            parts
                .entry("802-11-wireless-security".into())
                .or_default()
                .insert("psk".into(), Value::from(secret).try_to_owned()?);
            call(bus, here, "Update", &(parts,), 5000).await?;
        }
        let body = (ObjectPath::try_from(saved.as_str())?, device, place);
        let reply = call(bus, root, "ActivateConnection", &body, 10_000).await?;
        return Ok((None, reply.body().deserialize()?));
    }
    // NetworkManager asks the router which kind of password it wants.
    let mut parts = HashMap::from([
        (
            "connection",
            HashMap::from([("id", Value::from(spot.name.as_str()))]),
        ),
        (
            "802-11-wireless",
            HashMap::from([("ssid", Value::from(spot.raw.as_slice()))]),
        ),
    ]);
    if let Some(secret) = secret {
        parts.insert(
            "802-11-wireless-security",
            HashMap::from([("psk", Value::from(secret))]),
        );
    }
    let body = (parts, device, place);
    let reply = call(bus, root, "AddAndActivateConnection", &body, 10_000).await?;
    let (added, active) = reply
        .body()
        .deserialize::<(OwnedObjectPath, OwnedObjectPath)>()?;
    Ok((Some(added), active))
}

// ---- Bluetooth -------------------------------------------------------------------
const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";

fn parse_blue(tree: &Tree, everything: bool) -> Option<Blue> {
    let (adapter, info) = tree
        .iter()
        .filter_map(|(path, sides)| Some((path.to_string(), sides.get(ADAPTER)?)))
        .min_by(|a, b| a.0.cmp(&b.0))?;
    let on = get(info, "Powered").unwrap_or(false);
    let state: String = get(info, "PowerState").unwrap_or_default();
    let mut gears: Vec<_> = tree
        .iter()
        .filter_map(|(path, sides)| {
            let d = sides.get(DEVICE)?;
            let home: OwnedObjectPath = get(d, "Adapter")?;
            let gear = Gear {
                path: path.to_string(),
                name: get(d, "Alias")?,
                kind: get(d, "Icon").unwrap_or_default(),
                paired: get(d, "Paired").unwrap_or(false),
                on: get(d, "Connected").unwrap_or(false),
                battery: sides
                    .get("org.bluez.Battery1")
                    .and_then(|b| get(b, "Percentage")),
                near: get::<i16>(d, "RSSI").unwrap_or(-200).div_euclid(12),
            };
            // Nobody can choose between signals without a name.
            let known = gear.paired || gear.on || d.contains_key("Name");
            (on && home.as_str() == adapter && known && (everything || gear.on)).then_some(gear)
        })
        .collect();
    gears.sort_by_key(|d| (!d.on, !d.paired, Reverse(d.near), d.name.clone()));
    Some(Blue {
        adapter,
        on,
        blocked: state == "off-blocked",
        gears,
    })
}
#[derive(Default)]
struct BlueWatch {
    seeking: Option<String>,
    asked: u32,
}
impl BlueWatch {
    async fn seek(&mut self, bus: &Connection, home: Option<String>, again: bool) {
        if home == self.seeking && !again {
            return;
        }
        if let Some(old) = self.seeking.take() {
            let _ = call(bus, (BLUEZ, &old, ADAPTER), "StopDiscovery", &(), 2000).await;
        }
        if let Some(new) = &home {
            let _ = call(bus, (BLUEZ, new, ADAPTER), "StartDiscovery", &(), 2000).await;
        }
        self.seeking = home;
    }
}
async fn tie(path: &str) -> zbus::Result<()> {
    let bus = system().await?;
    match call(&bus, (BLUEZ, path, DEVICE), "Connect", &(), 30_000).await {
        Err(e) if !kind(&e).ends_with("AlreadyConnected") => Err(e),
        _ => Ok(()),
    }
}

// ---- power -----------------------------------------------------------------------
const UPOWER: Place = (
    "org.freedesktop.UPower",
    "/org/freedesktop/UPower/devices/DisplayDevice",
    "org.freedesktop.UPower.Device",
);
/// The current name and the one from before version 0.20.
const TUNERS: [Place; 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
        "org.freedesktop.UPower.PowerProfiles",
    ),
    (
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    ),
];
fn parse_battery(p: &Props) -> Option<Battery> {
    if get(p, "IsPresent") != Some(true) {
        return None;
    }
    let (state, span) = match get::<u32>(p, "State") {
        Some(1) => (Charge::Filling, "TimeToFull"),
        Some(2) => (Charge::Draining, "TimeToEmpty"),
        Some(4) => (Charge::Full, ""),
        _ => (Charge::Plugged, ""),
    };
    Some(Battery {
        charge: get::<f64>(p, "Percentage")?.round().clamp(0., 100.) as u8,
        state,
        minutes: get::<i64>(p, span).unwrap_or(0) / 60,
    })
}
/// Without UPower the kernel still tells the charge.
fn bare_battery() -> Option<Battery> {
    entries("/sys/class/power_supply")
        .iter()
        .filter(|p| read(p.join("type")) == "Battery" && read(p.join("scope")) != "Device")
        .find_map(|p| {
            Some(Battery {
                charge: read(p.join("capacity")).parse::<u8>().ok()?.min(100),
                state: match read(p.join("status")).as_str() {
                    "Charging" => Charge::Filling,
                    "Discharging" => Charge::Draining,
                    "Full" => Charge::Full,
                    _ => Charge::Plugged,
                },
                minutes: 0,
            })
        })
}
#[derive(Default)]
struct PowerWatch;

// ---- sound -----------------------------------------------------------------------
#[derive(Default)]
struct SoundWatch {
    /// The sink and what people call it.
    name: (String, String),
    open: bool,
    /// Shown once more when an answer is missing: one slow reply is not a missing device.
    seen: Option<Sound>,
}
fn parse_volume(raw: &str) -> Option<(u8, bool)> {
    let level: f32 = raw.split_whitespace().nth(1)?.parse().ok()?;
    Some(((level * 100.).round() as u8, raw.contains("[MUTED]")))
}
fn sink_name(id: &str, sinks: &Json) -> String {
    match id {
        "niri_rdp" => return "맥에서 나는 소리".into(),
        "auto_null" | "" => return String::new(),
        _ => {}
    }
    let about = sinks
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["name"] == id)
        .and_then(|s| s["description"].as_str())
        .unwrap_or("소리");
    // "500 Series Chipset Family HD Audio Speaker" says it all in its last word.
    let short = about
        .rsplit_once(" Audio ")
        .map_or(about, |(_, rest)| rest)
        .trim();
    match short {
        "Speaker" | "Speakers" => "스피커".into(),
        "Headphones" => "헤드폰".into(),
        _ => short.to_owned(),
    }
}

// ---- media -----------------------------------------------------------------------
const MPRIS: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PLAYER_PATH: &str = "/org/mpris/MediaPlayer2";

fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
/// Microseconds, whichever number type the player chose.
fn micros(props: &Props, key: &str) -> Option<f64> {
    match **props.get(key)? {
        Value::I64(n) => Some(n as f64),
        Value::U64(n) => Some(n as f64),
        Value::I32(n) => Some(f64::from(n)),
        Value::U32(n) => Some(f64::from(n)),
        Value::F64(n) => Some(n),
        _ => None,
    }
    .filter(|n| n.is_finite())
}
/// The file behind a file:// address. Pictures are never fetched from the network.
fn local(address: &str) -> Option<PathBuf> {
    let rest = address.strip_prefix("file://")?;
    let mut path = Vec::new();
    let mut bytes = rest[rest.find('/')?..].bytes();
    while let Some(b) = bytes.next() {
        path.push(if b == b'%' {
            let digit = |b: Option<u8>| char::from(b?).to_digit(16);
            (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8
        } else {
            b
        });
    }
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(path).into())
}
fn parse_media(player: &str, p: &Props) -> Option<Media> {
    let playing = match get::<String>(p, "PlaybackStatus")?.as_str() {
        "Playing" => true,
        "Paused" => false,
        _ => return None,
    };
    let about: Props = get(p, "Metadata").unwrap_or_default();
    let mut title = line(&get::<String>(&about, "xesam:title").unwrap_or_default());
    if title.is_empty() {
        // Browsers leave an empty, paused player behind.
        if !playing {
            return None;
        }
        let name = player.strip_prefix(MPRIS)?.trim_start_matches('.');
        title = name.split('.').next()?.to_owned();
    }
    let artists: Vec<String> = get(&about, "xesam:artist").unwrap_or_default();
    Some(Media {
        playing,
        player: player.to_owned(),
        title,
        artist: line(&artists.join(", ")),
        part: micros(&about, "mpris:length")
            .filter(|l| *l > 0.)
            .zip(micros(p, "Position"))
            .map(|(l, at)| ((at / l).clamp(0., 1.) * 1000.) as u16),
        cover: get::<String>(&about, "mpris:artUrl").and_then(|a| local(&a)),
        art: None,
        back: get(p, "CanGoPrevious").unwrap_or(true),
        next: get(p, "CanGoNext").unwrap_or(true),
    })
}
/// What is playing comes first, then what was shown before, so that a paused song stays.
fn choose(mut found: Vec<Media>, current: &str) -> Option<Media> {
    found.sort_by(|a, b| a.player.cmp(&b.player));
    found
        .into_iter()
        .min_by_key(|m| (!m.playing, m.player != current))
}
/// Two pixels per point, for scaled screens.
const ART: u32 = 96;
fn load_art(path: &Path) -> Option<Handle> {
    let about = fs::metadata(path).ok()?;
    if !about.is_file() || about.len() > 16 << 20 {
        return None;
    }
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(5000), Some(5000));
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let filter = image::imageops::FilterType::Triangle;
    let mut art = reader
        .decode()
        .ok()?
        .resize_to_fill(ART, ART, filter)
        .to_rgba8();
    // The software renderer does not round pictures.
    let radius = 16.;
    let middle = ART as f32 / 2.;
    for (x, y, pixel) in art.enumerate_pixels_mut() {
        let from = |v: u32| ((v as f32 + 0.5 - middle).abs() - middle + radius).max(0.);
        let cover = (radius + 0.5 - from(x).hypot(from(y))).clamp(0., 1.);
        pixel.0[3] = (f32::from(pixel.0[3]) * cover) as u8;
    }
    Some(Handle::from_rgba(ART, ART, art.into_raw()))
}
#[derive(Default)]
struct MediaWatch {
    current: String,
    art: Option<(PathBuf, Option<SystemTime>, Option<Handle>)>,
}
impl MediaWatch {
    async fn players(&self) -> zbus::Result<Vec<Media>> {
        let bus = session().await?;
        let names = zbus::fdo::DBusProxy::new(&bus).await?.list_names().await?;
        // One player that hangs must not hide the others. playerctld only repeats them.
        let found = join_all(
            names
                .iter()
                .map(|n| n.as_str())
                .filter(|n| n.starts_with(MPRIS) && !n.ends_with(".playerctld"))
                .map(|n| {
                    let bus = &bus;
                    async move {
                        let p = all(bus, (n, PLAYER_PATH, PLAYER), 1200).await.ok()?;
                        parse_media(n, &p)
                    }
                }),
        )
        .await;
        Ok(found.into_iter().flatten().collect())
    }
    async fn picture(&mut self, path: PathBuf) -> Option<Handle> {
        let known = self.art.take();
        let job = tokio::task::spawn_blocking(move || {
            let stamp = fs::metadata(&path).and_then(|m| m.modified()).ok();
            match known {
                Some(k) if (&k.0, k.1) == (&path, stamp) => k,
                _ => {
                    let art = load_art(&path);
                    (path, stamp, art)
                }
            }
        });
        self.art = job.await.ok();
        self.art.as_ref()?.2.clone()
    }
}

// ---- brightness --------------------------------------------------------------------
fn light_path() -> Option<PathBuf> {
    Some(dirs::state_dir()?.join("niri-control/light"))
}
/// The laptop's own screen, if niri is showing something on it.
async fn panel_light() -> Option<(String, u8)> {
    let light = crate::backlight::read()?;
    let ask = async {
        let socket = tokio::net::UnixStream::connect(std::env::var_os("NIRI_SOCKET")?);
        let mut socket = socket.await.ok()?;
        socket.write_all(b"\"Outputs\"\n").await.ok()?;
        let mut answer = String::new();
        BufReader::new(socket).read_line(&mut answer).await.ok()?;
        serde_json::from_str::<Json>(&answer).ok()
    };
    let outputs = timeout(Duration::from_secs(2), ask).await.ok()??;
    own_screen(&outputs["Ok"]["Outputs"]).then_some(light)
}
fn own_screen(outputs: &Json) -> bool {
    outputs
        .as_object()
        .into_iter()
        .flatten()
        .any(|(name, o)| crate::settings::built_in(name) && !o["current_mode"].is_null())
}

// ---- watching ----------------------------------------------------------------------
/// One subject: how to hear that it changed, and how to read it.
trait Source: Default + Send + 'static {
    /// Milliseconds to let a burst of events pass.
    const CALM: u64 = 60;
    fn listen(
        bell: &Notify,
        look: &watch::Receiver<Look>,
    ) -> impl Future<Output = zbus::Result<()>> + Send;
    fn read(&mut self, look: Look) -> impl Future<Output = News> + Send;
    /// Seconds after which to look even if nothing was heard.
    fn pause(look: Look) -> u64;
}
#[derive(Clone)]
struct Port {
    name: &'static str,
    look: watch::Receiver<Look>,
    bell: Arc<Notify>,
}
impl Hash for Port {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}
fn follow<S: Source>(port: &Port) -> impl Stream<Item = Msg> + use<S> {
    let port = port.clone();
    iced::stream::channel(4, async move |mut out| {
        let hear = async {
            loop {
                let _ = S::listen(&port.bell, &port.look).await;
                sleep(Duration::from_secs(5)).await;
            }
        };
        let work = async {
            let mut look = port.look.clone();
            let mut source = S::default();
            let mut last = None;
            loop {
                let now = *look.borrow_and_update();
                let news = source.read(now).await;
                // Only changes reach the event loop: every message redraws the surfaces.
                if last.as_ref() != Some(&news) {
                    last = Some(news.clone());
                    if out.send(Msg::News(Box::new(news))).await.is_err() {
                        return;
                    }
                }
                tokio::select! {
                    _ = port.bell.notified() => sleep(Duration::from_millis(S::CALM)).await,
                    changed = look.changed() => if changed.is_err() {
                        return;
                    },
                    _ = sleep(Duration::from_secs(S::pause(now))) => {}
                }
            }
        };
        tokio::select! { _ = work => {}, () = hear => {} }
    })
}
fn rule(sender: &'static str, interface: &'static str, member: &'static str) -> MatchRule<'static> {
    let rule = MatchRule::builder().msg_type(Type::Signal);
    rule.sender(sender)
        .and_then(|r| r.interface(interface))
        .and_then(|r| r.member(member))
        .expect("valid names")
        .build()
}
/// Ring for every wanted signal, and when one of these services starts or stops.
async fn hear(
    bus: Connection,
    services: &[&'static str],
    mut rules: Vec<MatchRule<'static>>,
    bell: &Notify,
    wanted: impl Fn(&Message) -> bool,
) -> zbus::Result<()> {
    const OWNER: &str = "NameOwnerChanged";
    for name in services {
        let owner = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.freedesktop.DBus")?
            .member(OWNER)?;
        rules.push(owner.arg0ns(*name)?.build());
    }
    let mut streams = vec![];
    for rule in rules {
        streams.push(MessageStream::for_match_rule(rule, &bus, Some(64)).await?);
    }
    let mut signals = select_all(streams);
    // Something may have happened before we listened.
    bell.notify_one();
    while let Some(Ok(signal)) = signals.next().await {
        let owner = signal.header().member().is_some_and(|m| m == OWNER);
        if owner || wanted(&signal) {
            bell.notify_one();
        }
    }
    Ok(())
}
/// The interface and the properties of a PropertiesChanged signal.
fn changed(signal: &Message) -> Option<(String, Props)> {
    let body = signal.body();
    let (interface, props, _) = body.deserialize::<(String, Props, Vec<String>)>().ok()?;
    Some((interface, props))
}

impl Source for NetWatch {
    async fn listen(bell: &Notify, look: &watch::Receiver<Look>) -> zbus::Result<()> {
        let rules = vec![rule(NM, PROPERTIES, "PropertiesChanged")];
        hear(system().await?, &[NM], rules, bell, |signal| {
            matches!(changed(signal), Some((i, _)) if match i.as_str() {
                NM | NM_DEVICE | NM_ACTIVE | NM_ADDRESS => true,
                // These two never rest while the radio is on.
                NM_WIRELESS | NM_SPOT => look.borrow().open,
                _ => false,
            })
        })
        .await
    }
    async fn read(&mut self, look: Look) -> News {
        News::Net(self.look_around(look).await.unwrap_or_else(bare_net))
    }
    fn pause(look: Look) -> u64 {
        match look.tab {
            Tab::Wifi if look.open => 4,
            _ if look.open => 10,
            _ => 30,
        }
    }
}
impl Source for BlueWatch {
    const CALM: u64 = 250;
    async fn listen(bell: &Notify, look: &watch::Receiver<Look>) -> zbus::Result<()> {
        let manager = "org.freedesktop.DBus.ObjectManager";
        let rules = vec![
            rule(BLUEZ, PROPERTIES, "PropertiesChanged"),
            rule(BLUEZ, manager, "InterfacesAdded"),
            rule(BLUEZ, manager, "InterfacesRemoved"),
        ];
        hear(system().await?, &[BLUEZ], rules, bell, |signal| {
            let look = *look.borrow();
            if look.open && look.tab == Tab::Bluetooth {
                return true;
            }
            // Passing devices announce themselves all the time.
            match changed(signal) {
                Some((i, p)) if i == DEVICE => ["Connected", "Paired", "Alias"]
                    .iter()
                    .any(|k| p.contains_key(*k)),
                Some((i, _)) => i == ADAPTER || i == "org.bluez.Battery1",
                None => signal
                    .body()
                    .deserialize_unchecked::<ObjectPath>()
                    .is_ok_and(|path| !path.contains("/dev_")),
            }
        })
        .await
    }
    async fn read(&mut self, look: Look) -> News {
        let fitted = || {
            entries("/sys/class/bluetooth")
                .iter()
                .any(|p| p.to_string_lossy().contains("/hci"))
                .then(Blue::default)
        };
        let Ok(bus) = system().await else {
            return News::Blue(fitted());
        };
        let tree = objects(&bus, BLUEZ, "/").await.unwrap_or_default();
        let blue = parse_blue(&tree, look.open).or_else(fitted);
        let home = blue
            .as_ref()
            .filter(|b| b.on && look.open && look.tab == Tab::Bluetooth)
            .map(|b| b.adapter.clone());
        self.seek(&bus, home, self.asked != look.scan).await;
        self.asked = look.scan;
        News::Blue(blue)
    }
    fn pause(look: Look) -> u64 {
        if look.open { 8 } else { 60 }
    }
}
impl Source for PowerWatch {
    async fn listen(bell: &Notify, _: &watch::Receiver<Look>) -> zbus::Result<()> {
        let names = [UPOWER.0, TUNERS[0].0];
        let rules = names.map(|name| rule(name, PROPERTIES, "PropertiesChanged"));
        hear(
            system().await?,
            &names,
            rules.into(),
            bell,
            |signal| matches!(changed(signal), Some((i, _)) if i == UPOWER.2 || i == TUNERS[0].2),
        )
        .await
    }
    async fn read(&mut self, _: Look) -> News {
        let mut power = Power::default();
        let Ok(bus) = system().await else {
            power.battery = bare_battery();
            return News::Power(power);
        };
        power.battery = match all(&bus, UPOWER, 1500).await {
            Ok(p) => parse_battery(&p),
            Err(_) => bare_battery(),
        };
        for place in TUNERS {
            let Ok(p) = all(&bus, place, 1500).await else {
                continue;
            };
            let offered: HashSet<String> = get::<Vec<Props>>(&p, "Profiles")
                .unwrap_or_default()
                .iter()
                .filter_map(|p| get(p, "Profile"))
                .collect();
            power.profiles = PROFILES
                .iter()
                .map(|p| p.0)
                .filter(|id| offered.contains(*id))
                .collect();
            power.profile = get(&p, "ActiveProfile").unwrap_or_default();
            break;
        }
        News::Power(power)
    }
    fn pause(_: Look) -> u64 {
        60
    }
}
impl Source for SoundWatch {
    async fn listen(bell: &Notify, _: &watch::Receiver<Look>) -> zbus::Result<()> {
        let mut child = crate::ipc::watcher("pactl", &["subscribe"])
            .map_err(|e| zbus::Error::InputOutput(Arc::new(e)))?;
        if let Some(out) = child.stdout.take() {
            let mut lines = BufReader::new(out).lines();
            bell.notify_one();
            while let Ok(Some(l)) = lines.next_line().await {
                if [" on sink #", " on server", " on card"]
                    .iter()
                    .any(|k| l.contains(k))
                {
                    bell.notify_one();
                }
            }
        }
        let _ = child.wait().await;
        Ok(())
    }
    async fn read(&mut self, look: Look) -> News {
        let (volume, id) = tokio::join!(
            query(&["wpctl", "get-volume", SINK]),
            query(&["pactl", "get-default-sink"])
        );
        let Some((level, muted)) = parse_volume(&volume) else {
            return News::Sound(self.seen.take());
        };
        // Names rarely change; opening the panel is a good moment to check.
        if self.name.0 != id || look.open && !self.open {
            let sinks = query(&["pactl", "-f", "json", "list", "sinks"]).await;
            let sinks = serde_json::from_str(&sinks).unwrap_or_default();
            self.name = (id.clone(), sink_name(&id, &sinks));
        }
        self.open = look.open;
        self.seen = Some(Sound {
            level,
            muted,
            name: self.name.1.clone(),
        });
        News::Sound(self.seen.clone())
    }
    fn pause(look: Look) -> u64 {
        if look.open { 10 } else { 60 }
    }
}
impl Source for MediaWatch {
    async fn listen(bell: &Notify, _: &watch::Receiver<Look>) -> zbus::Result<()> {
        let rules = [(PROPERTIES, "PropertiesChanged"), (PLAYER, "Seeked")];
        let rules = rules.map(|(interface, member)| {
            let rule = MatchRule::builder().msg_type(Type::Signal);
            let rule = rule.interface(interface)?.member(member)?;
            zbus::Result::Ok(rule.path(PLAYER_PATH)?.build())
        });
        let rules = rules.into_iter().collect::<zbus::Result<_>>()?;
        hear(session().await?, &[MPRIS], rules, bell, |_| true).await
    }
    async fn read(&mut self, _: Look) -> News {
        let found = self.players().await.unwrap_or_default();
        let mut song = choose(found, &self.current);
        if let Some(m) = &mut song {
            self.current = m.player.clone();
            if let Some(path) = m.cover.clone() {
                m.art = self.picture(path).await;
            }
        }
        News::Media(song)
    }
    fn pause(look: Look) -> u64 {
        if look.open { 1 } else { 60 }
    }
}
#[derive(Default)]
struct LightWatch;
impl Source for LightWatch {
    // Nothing announces the backlight, but it only matters while the panel is open.
    async fn listen(_: &Notify, _: &watch::Receiver<Look>) -> zbus::Result<()> {
        std::future::pending().await
    }
    async fn read(&mut self, _: Look) -> News {
        News::Light(panel_light().await)
    }
    fn pause(look: Look) -> u64 {
        if look.open || look.settings { 1 } else { 30 }
    }
}

// ---- changing things ---------------------------------------------------------------
async fn perform(action: Action, secret: Option<Password>) -> Outcome {
    let bus = async { system().await.map_err(|_| FAILED) };
    let said = |words| move |e: zbus::Error| explain(&e, words);
    match &action {
        Action::Theme(dark) => {
            let scheme = if *dark { "prefer-dark" } else { "prefer-light" };
            // appearance.rs answers the change and keeps the theme of older apps in step.
            execute(&["gsettings", "set", IFACE, "color-scheme", scheme]).await
        }
        Action::Mute => execute(&["wpctl", "set-mute", SINK, "toggle"]).await,
        Action::Sound(level) => {
            execute(&["wpctl", "set-volume", SINK, &format!("{level}%")]).await?;
            if *level > 0 {
                execute(&["wpctl", "set-mute", SINK, "0"]).await?;
            }
            Ok(())
        }
        Action::Light(Some(device), level) => crate::backlight::set(device, *level).await,
        Action::Light(None, level) => light_path()
            .and_then(|file| {
                fs::create_dir_all(file.parent()?).ok()?;
                fs::write(file, level.to_string()).ok()
            })
            .ok_or("밝기를 저장하지 못했습니다"),
        Action::Profile(name) => {
            let bus = bus.await?;
            let first = set(&bus, TUNERS[0], "ActiveProfile", *name).await;
            match first {
                Err(e) if kind(&e).ends_with("ServiceUnknown") => {
                    set(&bus, TUNERS[1], "ActiveProfile", *name).await
                }
                other => other,
            }
            .map_err(said(FAILED))
        }
        Action::Media(player, method) => {
            let bus = session().await.map_err(|_| FAILED)?;
            let place = (player.as_str(), PLAYER_PATH, PLAYER);
            call(&bus, place, method, &(), 3000)
                .await
                .map(drop)
                .map_err(|_| "재생 프로그램이 응답하지 않습니다")
        }
        Action::Network => {
            let mut child = Command::new("nm-connection-editor")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "연결 편집기를 열지 못했습니다")?;
            tokio::spawn(async move { child.wait().await });
            Ok(())
        }
        Action::WifiPower(on) => set(&bus.await?, (NM, NM_ROOT, NM), "WirelessEnabled", *on)
            .await
            .map_err(said(FAILED)),
        Action::Leave(device) => {
            let place = (NM, device.as_str(), NM_DEVICE);
            call(&bus.await?, place, "Disconnect", &(), 5000)
                .await
                .map(drop)
                .map_err(said("끊지 못했습니다"))
        }
        Action::Join(device, spot) => {
            join(device, spot, secret.as_ref().map(|s| s.0.as_str())).await
        }
        Action::BluePower(home, on) => set(&bus.await?, (BLUEZ, home, ADAPTER), "Powered", *on)
            .await
            .map_err(said(FAILED)),
        Action::Pair(_) => Err(FAILED), // Needs answers; see `pair`.
        Action::Tie(path) => tie(path).await.map_err(said("기기를 켜고 가까이 두세요")),
        Action::Untie(path) => call(
            &bus.await?,
            (BLUEZ, path, DEVICE),
            "Disconnect",
            &(),
            10_000,
        )
        .await
        .map(drop)
        .map_err(said("끊지 못했습니다")),
        Action::Forget(home, path) => {
            let gone = ObjectPath::try_from(path.as_str()).map_err(|_| FAILED)?;
            call(
                &bus.await?,
                (BLUEZ, home, ADAPTER),
                "RemoveDevice",
                &(gone,),
                5000,
            )
            .await
            .map(drop)
            .map_err(said("지우지 못했습니다"))
        }
    }
}
fn dispatch(action: Action, secret: Option<Password>) -> Task<Msg> {
    Task::perform(perform(action.clone(), secret), move |result| {
        Msg::Finished(action.clone(), result)
    })
}

// ---- the panel ---------------------------------------------------------------------
/// A slider shows its own value while it moves and follows the system otherwise.
#[derive(Debug, Default)]
struct Slide {
    value: u8,
    serial: u64,
    /// Not written yet.
    fresh: bool,
    writing: bool,
    held: bool,
    wheel: Wheel,
}
/// Turns scroll events into whole notches.
#[derive(Debug, Default)]
struct Wheel {
    part: f32,
    /// A wheel reports each notch twice: as a line and then as its pixels.
    counted: bool,
}
impl Wheel {
    fn turn(&mut self, delta: mouse::ScrollDelta) -> f32 {
        let moved = match delta {
            mouse::ScrollDelta::Lines { y, .. } => {
                self.counted = true;
                self.part = 0.;
                return if y == 0. { 0. } else { y.signum() };
            }
            mouse::ScrollDelta::Pixels { y, .. } if y != 0. => y / 20.,
            mouse::ScrollDelta::Pixels { .. } => return 0.,
        };
        if std::mem::take(&mut self.counted) {
            return 0.;
        }
        if self.part * moved < 0. {
            self.part = 0.;
        }
        self.part += moved;
        let whole = self.part.trunc();
        self.part -= whole;
        whole
    }
}
/// Something the keyboard can reach.
#[derive(Debug, Clone)]
enum Stop {
    Send(Msg),
    Slide(bool),
    Field,
}
pub struct Control {
    net: Net,
    blue: Option<Blue>,
    power: Power,
    sound: Option<Sound>,
    media: Option<Media>,
    /// The laptop's own screen and its brightness.
    panel: Option<(String, u8)>,
    /// Whether the screen has been looked at, so nothing is dimmed by mistake.
    lit: bool,
    pub dark: bool,
    tab: Tab,
    look: watch::Sender<Look>,
    bells: [(&'static str, Arc<Notify>); 6],
    /// Volume and brightness.
    slides: [Slide; 2],
    /// Muted or not, before the system has confirmed it.
    quiet: Option<bool>,
    /// The chosen power profile, until the system has answered.
    tuned: Option<&'static str>,
    /// Brightness of a remote screen.
    remote: u8,
    busy: [Option<Action>; 2],
    confirmation: Option<(Action, Instant)>,
    /// Counts searches; the one still turning, if any.
    scan: u32,
    scanning: Option<u32>,
    asking: Option<(String, Spot)>,
    password: Password,
    pairing: Option<watch::Sender<Option<bool>>>,
    code: Option<(String, bool)>,
    /// Words, and whether they report a failure.
    feedback: Option<(&'static str, bool)>,
    ring: Option<String>,
    stops: RefCell<Vec<(String, Stop)>>,
}

impl Control {
    pub fn new() -> Self {
        let remote = light_path()
            .and_then(|path| read(path).parse::<u8>().ok())
            .unwrap_or(100)
            .clamp(30, 100);
        let mut slides = [Slide::default(), Slide::default()];
        slides[1].value = remote;
        Self {
            net: Net::default(),
            blue: None,
            power: Power::default(),
            sound: None,
            media: None,
            panel: None,
            lit: false,
            dark: true,
            tab: Tab::Home,
            look: watch::channel(Look::default()).0,
            bells: ["net", "blue", "power", "sound", "media", "light"]
                .map(|name| (name, Arc::new(Notify::new()))),
            slides,
            quiet: None,
            tuned: None,
            remote,
            busy: [None, None],
            confirmation: None,
            scan: 0,
            scanning: None,
            asking: None,
            password: Password::default(),
            pairing: None,
            code: None,
            feedback: None,
            ring: None,
            stops: RefCell::default(),
        }
    }

    /// Runs for as long as the shell. Nothing is asked twice unless something happened.
    pub fn subscription(&self) -> Subscription<Msg> {
        fn watch<S: Source>(c: &Control, i: usize) -> Subscription<Msg> {
            let (name, bell) = c.bells[i].clone();
            let look = c.look.subscribe();
            Subscription::run_with(Port { name, look, bell }, follow::<S>)
        }
        let mut subs = vec![
            watch::<NetWatch>(self, 0),
            watch::<BlueWatch>(self, 1),
            watch::<PowerWatch>(self, 2),
            watch::<SoundWatch>(self, 3),
            watch::<MediaWatch>(self, 4),
            watch::<LightWatch>(self, 5),
        ];
        if self.look.borrow().open {
            subs.push(iced::event::listen_with(keys));
        }
        Subscription::batch(subs)
    }

    pub fn dim(&self) -> f32 {
        if self.lit && self.panel.is_none() {
            f32::from(100 - self.remote) / 100.
        } else {
            0.
        }
    }

    pub fn panel_brightness(&self) -> Option<u8> {
        self.panel.as_ref().map(|_| self.slides[1].value)
    }

    /// Follow the hardware keys in Settings without taking over its keyboard.
    pub fn watch_brightness(&self, visible: bool) {
        self.look
            .send_if_modified(|look| std::mem::replace(&mut look.settings, visible) != visible);
    }

    /// Tell the watchers what is on screen.
    fn point(&self, open: bool) {
        let now = Look {
            open,
            settings: false,
            tab: self.tab,
            scan: self.scan,
        };
        self.look
            .send_if_modified(|look| std::mem::replace(look, now) != now);
    }

    /// Called when the panel opens; `false` only has everything read once more.
    pub fn refresh(&self, open: bool) -> Task<Msg> {
        if open {
            self.point(true);
        } else {
            self.ring_all();
        }
        Task::none()
    }
    fn ring_all(&self) {
        for (_, bell) in &self.bells {
            bell.notify_one();
        }
    }

    /// Forget half-given answers and old complaints.
    fn settle(&mut self) {
        if let Some(sender) = self.pairing.take() {
            let _ = sender.send(Some(false));
        }
        self.code = None;
        self.asking = None;
        self.password = Password::default();
        self.feedback = None;
        self.confirmation = None;
    }
    pub fn collapse(&mut self) {
        self.settle();
        self.tab = Tab::Home;
        self.ring = None;
        self.point(false);
    }

    /// The open sub-page, named like the command that opens it.
    pub fn page(&self) -> Option<&'static str> {
        match self.tab {
            Tab::Home => None,
            Tab::Wifi => Some("wifi"),
            Tab::Bluetooth => Some("bluetooth"),
        }
    }

    /// Escape first ends a question; true if there was one.
    pub fn escape(&mut self) -> bool {
        let asked = self.busy_with_input();
        if asked {
            self.settle();
        }
        asked
    }

    /// A password or pairing answer is being given; losing focus must not throw it away.
    pub fn busy_with_input(&self) -> bool {
        self.asking.is_some() || self.pairing.is_some()
    }

    fn muted(&self) -> bool {
        self.quiet
            .unwrap_or(self.sound.as_ref().is_some_and(|s| s.muted))
    }

    /// Everything the top bar shows about this machine.
    pub fn status(&self) -> Status {
        let mut icons = Vec::new();
        let mut lines = Vec::new();
        let mut add = |icon, words| {
            icons.push(icon);
            lines.push(words);
        };
        let wired = self.net.wired.as_ref().filter(|w| w.on);
        let wifi = self.net.wifi.as_ref().filter(|w| !w.device.is_empty());
        if let Some(w) = wired {
            add(BarIcon::Glyph(g::ETHERNET, Level::Fine), w.words());
        }
        if let Some(w) = wifi {
            add(BarIcon::Wifi(w.signal()), w.words());
        }
        if wired.is_none() && wifi.is_none() {
            add(
                BarIcon::Glyph(glyph::OFFLINE, Level::Off),
                "연결 안 됨".into(),
            );
        }
        if let Some(b) = self.blue.as_ref().filter(|b| b.on) {
            add(BarIcon::Glyph(b.glyph(), Level::Fine), b.words());
        }
        if self.sound.as_ref().is_some_and(|s| !s.name.is_empty()) {
            let (muted, value) = (self.muted(), self.slides[0].value);
            let words = if muted {
                "음소거".into()
            } else {
                format!("소리 {value}%")
            };
            let level = if muted { Level::Off } else { Level::Fine };
            add(BarIcon::Glyph(g::speaker(muted, value), level), words);
        }
        if let Some(b) = self.power.battery {
            lines.push(b.words());
        }
        Status {
            words: lines.join("\n"),
            battery: self.power.battery,
            icons,
            media: self.media.as_ref().map(|m| {
                let name = match m.artist.as_str() {
                    "" => m.title.clone(),
                    artist => format!("{}\n{artist}", m.title),
                };
                (m.playing, name, Msg::Track("PlayPause"))
            }),
        }
    }

    /// Cutting the wireless link this screen is watched over cannot be undone from here.
    fn cuts_off(&self, action: &Action) -> bool {
        matches!(
            action,
            Action::WifiPower(false) | Action::Leave(_) | Action::Join(..)
        ) && self.net.wifi.as_ref().is_some_and(|w| !w.name.is_empty())
            && !self.net.wired.as_ref().is_some_and(|w| w.on)
            && self.panel.is_none()
    }

    fn run_action(&mut self, action: Action) -> Task<Msg> {
        let slot = action.slot();
        if slot.is_some_and(|i| self.busy[i].is_some()) {
            return Task::none();
        }
        if let Action::Join(device, spot) = &action
            && spot.lock == Lock::Key
            && spot.saved.is_none()
            && self.password.0.is_empty()
        {
            return self.ask(device.clone(), spot.clone(), None);
        }
        let cuts = self.cuts_off(&action);
        if (cuts || matches!(action, Action::Forget(..)))
            && !self
                .confirmation
                .as_ref()
                .is_some_and(|(old, t)| old.same(&action) && t.elapsed() < Duration::from_secs(6))
        {
            self.confirmation = Some((action, Instant::now()));
            let words = if cuts {
                "원격 접속이 끊길 수 있습니다. 한 번 더 누르세요."
            } else {
                "한 번 더 누르면 이 기기를 지웁니다."
            };
            self.feedback = Some((words, false));
            return Task::none();
        }
        let secret = matches!(action, Action::Join(..))
            .then(|| std::mem::take(&mut self.password))
            .filter(|s| !s.0.is_empty());
        self.confirmation = None;
        self.feedback = None;
        if let Some(i) = slot {
            self.asking = None;
            self.busy[i] = Some(action.clone());
        }
        match &action {
            Action::Mute => self.quiet = Some(!self.muted()),
            Action::Theme(dark) => self.dark = *dark,
            Action::Profile(name) => self.tuned = Some(name),
            Action::Pair(path) => {
                let (sender, receiver) = watch::channel(None);
                self.pairing = Some(sender);
                let path = path.clone();
                return Task::stream(iced::stream::channel(4, async move |mut out| {
                    let result = pair(&path, out.clone(), receiver).await;
                    let result = result.map_err(|e| explain(&e, NO_LINK));
                    let _ = out.send(Msg::Finished(action, result)).await;
                }));
            }
            _ => {}
        }
        dispatch(action, secret)
    }

    fn ask(&mut self, device: String, spot: Spot, words: Option<&'static str>) -> Task<Msg> {
        self.asking = Some((device, spot));
        self.password = Password::default();
        self.feedback = words.map(|w| (w, true));
        self.ring = None;
        // The field exists only after the next drawing.
        Task::future(sleep(Duration::from_millis(60))).then(|()| widget::operation::focus(PASSWORD))
    }

    /// Slider movement: one write at a time, and always the last value.
    fn slide(&mut self, lamp: bool, value: u8) -> Task<Msg> {
        if lamp {
            let value = value.clamp(self.darkest(), 100);
            self.slides[1].value = value;
            if self.panel.is_none() {
                (self.remote, self.lit) = (value, true);
            }
        } else {
            self.slides[0].value = value;
            if value > 0 {
                self.quiet = Some(false);
            }
        }
        let s = &mut self.slides[usize::from(lamp)];
        s.serial += 1;
        (s.fresh, s.held) = (true, true);
        self.write(lamp)
    }
    fn write(&mut self, lamp: bool) -> Task<Msg> {
        let s = &mut self.slides[usize::from(lamp)];
        if s.writing || !s.fresh {
            return Task::none();
        }
        (s.fresh, s.writing) = (false, true);
        let action = if lamp {
            Action::Light(self.panel.as_ref().map(|p| p.0.clone()), s.value)
        } else {
            Action::Sound(s.value)
        };
        dispatch(action, None)
    }
    /// The brightness as the system knows it.
    fn lamp(&self) -> u8 {
        self.panel.as_ref().map_or(self.remote, |p| p.1)
    }
    /// The darkest setting that still lets the slider be found again.
    fn darkest(&self) -> u8 {
        if self.panel.is_none() {
            30
        } else {
            crate::backlight::MIN_BRIGHTNESS
        }
    }
    fn roll(&mut self, lamp: bool, delta: mouse::ScrollDelta) -> Task<Msg> {
        let notches = self.slides[usize::from(lamp)].wheel.turn(delta);
        self.nudge(lamp, notches)
    }
    fn nudge(&mut self, lamp: bool, notches: f32) -> Task<Msg> {
        if notches == 0. || !lamp && self.sound.as_ref().is_none_or(|s| s.name.is_empty()) {
            return Task::none();
        }
        let least = if lamp { self.darkest() } else { 0 };
        let now = f32::from(self.slides[usize::from(lamp)].value);
        // Louder than 100 % is kept, never reached from here.
        let value = (now + notches * STEP).clamp(f32::from(least), now.max(100.)) as u8;
        self.slide(lamp, value)
    }
    /// Let go of our own value once the system has had time to report.
    fn release(&self, lamp: bool) -> Task<Msg> {
        let serial = self.slides[usize::from(lamp)].serial;
        Task::perform(sleep(Duration::from_millis(800)), move |()| {
            Msg::Settle(lamp, serial)
        })
    }

    fn search(&mut self) -> Task<Msg> {
        let (on, seconds) = match self.tab {
            Tab::Wifi => (self.net.wifi.as_ref().is_some_and(|w| w.on), 6),
            Tab::Bluetooth => (self.blue.as_ref().is_some_and(|b| b.on), 10),
            Tab::Home => (false, 0),
        };
        if !on {
            return Task::none();
        }
        self.scan += 1;
        self.scanning = Some(self.scan);
        self.point(true);
        let serial = self.scan;
        Task::perform(sleep(Duration::from_secs(seconds)), move |()| {
            Msg::Scanned(serial)
        })
    }

    fn learn(&mut self, news: News) -> Task<Msg> {
        match news {
            News::Net(net) => {
                // Switched on from elsewhere, or by our own switch: look around at once.
                let on = |n: &Net| n.wifi.as_ref().is_some_and(|w| w.on);
                let woke = !on(&self.net) && on(&net);
                self.net = net;
                if self.tab == Tab::Wifi {
                    if self.net.wifi.is_none() {
                        return self.update(Msg::Back);
                    }
                    if woke {
                        return self.search();
                    }
                }
            }
            News::Blue(blue) => {
                let on = |b: &Option<Blue>| b.as_ref().is_some_and(|b| b.on);
                let woke = !on(&self.blue) && on(&blue);
                self.blue = blue;
                if self.tab == Tab::Bluetooth {
                    if self.blue.is_none() {
                        return self.update(Msg::Back);
                    }
                    if woke {
                        return self.search();
                    }
                }
            }
            News::Power(power) => {
                self.power = power;
                self.tuned = None;
            }
            News::Sound(sound) => {
                if let Some(s) = sound.as_ref().filter(|_| !self.slides[0].held) {
                    self.slides[0].value = s.level;
                }
                self.sound = sound;
            }
            News::Media(media) => self.media = media,
            News::Light(light) => {
                self.lit = true;
                self.panel = light;
                if !self.slides[1].held {
                    self.slides[1].value = self.lamp();
                }
            }
        }
        Task::none()
    }

    fn finish(&mut self, action: Action, result: Outcome) -> Task<Msg> {
        if let Some(i) = action.slot() {
            self.busy[i] = None;
        }
        match &action {
            Action::Sound(_) | Action::Light(..) => {
                let lamp = matches!(action, Action::Light(..));
                self.slides[usize::from(lamp)].writing = false;
                if self.slides[usize::from(lamp)].fresh {
                    return self.write(lamp);
                }
                if let Err(words) = result {
                    self.feedback = Some((words, true));
                }
                self.bells[if lamp { 5 } else { 3 }].1.notify_one();
                return self.release(lamp);
            }
            Action::Mute if result.is_ok() => return self.release(false),
            Action::Mute => self.quiet = None,
            Action::Theme(dark) if result.is_err() => self.dark = !dark,
            Action::Profile(_) if result.is_err() => self.tuned = None,
            Action::Pair(_) => {
                self.code = None;
                if self.pairing.take().is_none() {
                    let open = self.look.borrow().open;
                    self.feedback = open.then_some(("취소했습니다", false));
                    return Task::none();
                }
            }
            Action::Network if result.is_ok() => return Task::done(Msg::Close),
            Action::WifiPower(true) | Action::BluePower(_, true) if result.is_ok() => {
                self.ring_all();
                return self.search();
            }
            _ => {}
        }
        self.ring_all();
        let Err(words) = result else {
            return Task::none();
        };
        let open = self.look.borrow().open;
        if let (WRONG, true, Tab::Wifi, Action::Join(device, spot)) =
            (words, open, self.tab, action)
        {
            return self.ask(device, spot, Some(WRONG));
        }
        self.feedback = open.then_some((words, true));
        Task::none()
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::News(news) => return self.learn(*news),
            Msg::Action(action) => return self.run_action(action),
            Msg::Finished(action, result) => return self.finish(action, result),
            Msg::Track(method) => {
                if let Some(m) = &self.media {
                    let action = Action::Media(m.player.clone(), method);
                    return self.run_action(action);
                }
            }
            Msg::Volume(value) => return self.slide(false, value),
            Msg::Brightness(value) => return self.slide(true, value),
            Msg::Wheel(delta) => return self.roll(false, delta),
            Msg::Roll(lamp, delta) => return self.roll(lamp, delta),
            Msg::Settle(lamp, serial) => {
                let s = &mut self.slides[usize::from(lamp)];
                if s.serial == serial && !s.writing {
                    s.held = false;
                    if lamp {
                        self.slides[1].value = self.lamp();
                    } else {
                        self.quiet = None;
                        if let Some(sound) = &self.sound {
                            s.value = sound.level;
                        }
                    }
                }
            }
            Msg::Wifi | Msg::Bluetooth | Msg::Back => {
                self.settle();
                self.ring = None;
                self.scanning = None;
                self.tab = match msg {
                    Msg::Wifi => Tab::Wifi,
                    Msg::Bluetooth => Tab::Bluetooth,
                    _ => Tab::Home,
                };
                self.point(true);
                return self.search();
            }
            Msg::Scan => {
                self.feedback = None;
                return self.search();
            }
            Msg::Scanned(serial) => {
                if self.scanning == Some(serial) {
                    self.scanning = None;
                }
            }
            Msg::PairCode(code, confirm) => {
                self.code = (self.pairing.is_some() && !code.is_empty()).then_some((code, confirm));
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
                    && let Some((device, spot)) = self.asking.clone()
                {
                    return self.run_action(Action::Join(device, spot));
                }
            }
            Msg::Cancel => self.settle(),
            Msg::Key(step) => return self.step(step),
            Msg::Lock | Msg::Settings | Msg::Close | Msg::Wallpaper | Msg::Capture => {}
        }
        Task::none()
    }

    fn step(&mut self, step: Step) -> Task<Msg> {
        let stops = self.stops.borrow().clone();
        let at = stops
            .iter()
            .position(|(key, _)| Some(key) == self.ring.as_ref());
        match (step, at.map(|i| &stops[i].1)) {
            (Step::Press, Some(Stop::Send(msg))) => return Task::done(msg.clone()),
            (Step::Less, Some(Stop::Slide(lamp))) => return self.nudge(*lamp, -1.),
            (Step::More, Some(Stop::Slide(lamp))) => return self.nudge(*lamp, 1.),
            (Step::Next | Step::Previous, _) if !stops.is_empty() => {
                let last = stops.len() - 1;
                let to = match (step, at) {
                    (Step::Next, Some(i)) if i < last => i + 1,
                    (Step::Next, _) => 0,
                    (_, None | Some(0)) => last,
                    (_, Some(i)) => i - 1,
                };
                let (key, stop) = &stops[to];
                self.ring = Some(key.clone());
                // Keep the chosen row in sight.
                let rows = |(key, _): &&(String, Stop)| key.starts_with("row ");
                let before = stops[..to].iter().filter(rows).count() as f32;
                let count = stops.iter().filter(rows).count() as f32;
                let y = if key.starts_with("row ") {
                    before / (count - 1.).max(1.)
                } else {
                    return match stop {
                        Stop::Field => widget::operation::focus(PASSWORD),
                        // Nothing has this name, so the field lets go.
                        _ => widget::operation::focus("nothing"),
                    };
                };
                return widget::operation::snap_to(
                    LIST,
                    widget::scrollable::RelativeOffset { x: 0., y },
                );
            }
            _ => {}
        }
        Task::none()
    }
}

fn keys(event: iced::Event, status: iced::event::Status, _: iced::window::Id) -> Option<Msg> {
    let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    let taken = status == iced::event::Status::Captured;
    let step = match key.as_ref() {
        Key::Named(Named::Tab) if modifiers.shift() => Step::Previous,
        Key::Named(Named::Tab) => Step::Next,
        _ if taken => return None,
        Key::Named(Named::Enter | Named::Space) | Key::Character(" ") => Step::Press,
        Key::Named(Named::ArrowLeft) => Step::Less,
        Key::Named(Named::ArrowRight) => Step::More,
        _ => return None,
    };
    Some(Msg::Key(step))
}

// ---- views -------------------------------------------------------------------------
/// How wide one line of text is.
fn width(words: &str, size: f32, font: iced::Font) -> f32 {
    use iced::advanced::{Text, graphics::text::Paragraph, text::Paragraph as _};
    Paragraph::with_text(Text {
        content: words,
        bounds: iced::Size::INFINITE,
        size: size.into(),
        line_height: text::LineHeight::default(),
        font,
        align_x: text::Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::None,
    })
    .min_width()
}
/// As much of a name as fits, on one line.
fn elide(words: &str, size: f32, font: iced::Font, room: f32) -> String {
    let whole: String = words
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if width(&whole, size, font) <= room {
        return whole;
    }
    let letters: Vec<char> = whole.chars().collect();
    let cut = |n: usize| {
        letters[..n]
            .iter()
            .collect::<String>()
            .trim_end()
            .to_owned()
            + "…"
    };
    let counts: Vec<usize> = (0..letters.len()).collect();
    let fits = counts.partition_point(|n| width(&cut(*n), size, font) <= room);
    cut(fits.saturating_sub(1))
}

/// A turning arc that asks for its own frames, so nothing runs once it is gone.
struct Spinner;
impl canvas::Program<Msg> for Spinner {
    type State = Option<(Instant, Instant)>;
    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        _: iced::Rectangle,
        _: mouse::Cursor,
    ) -> Option<canvas::Action<Msg>> {
        let iced::Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        let (since, _) = state.get_or_insert((*now, *now));
        *state = Some((*since, *now));
        Some(canvas::Action::request_redraw_at(
            *now + Duration::from_millis(80),
        ))
    }
    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        theme: &Theme,
        bounds: iced::Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let turned = state.map_or(0., |(since, now)| (now - since).as_secs_f32());
        let start = iced::Radians(turned * 5.5);
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        // Strokes are wider than the area the renderer clears for them; this covers it all.
        frame.fill_rectangle(iced::Point::ORIGIN, bounds.size(), iced::Color::TRANSPARENT);
        let arc = canvas::Path::new(|p| {
            p.arc(canvas::path::Arc {
                center: frame.center(),
                radius: bounds.width / 2. - 2.,
                start_angle: start,
                end_angle: start + iced::Radians(4.4),
            });
        });
        let stroke = canvas::Stroke::default()
            .with_width(2.)
            .with_line_cap(canvas::LineCap::Round)
            .with_color(ui::Tone::of(theme).accent);
        frame.stroke(&arc, stroke);
        vec![frame.into_geometry()]
    }
}
fn spinner<'a>(size: f32) -> Element<'a, Msg> {
    canvas(Spinner).width(size).height(size).into()
}
/// The scroll bar's room next to a list that is longer than the page.
fn beside(rows: usize) -> f32 {
    if rows > 8 { 12. } else { 0. }
}
fn tail<'a>(words: String) -> text::Text<'a> {
    text(words).size(12.5).style(ui::dim)
}

impl Control {
    /// Makes something reachable with Tab and marks it while it is chosen.
    fn stop<'a>(
        &self,
        key: impl Into<String>,
        radius: f32,
        stop: Stop,
        content: impl Into<Element<'a, Msg>>,
    ) -> Element<'a, Msg> {
        let key = key.into();
        let here = self.ring.as_ref() == Some(&key);
        self.stops.borrow_mut().push((key, stop));
        if !here {
            return content.into();
        }
        let mark = container(space()).width(Fill).height(Fill);
        stack![
            content.into(),
            mark.style(move |theme: &Theme| container::Style {
                border: iced::border::rounded(radius)
                    .width(2)
                    .color(ui::Tone::of(theme).strong),
                ..Default::default()
            })
        ]
        .into()
    }
    fn small<'a>(
        &self,
        glyph: &'static str,
        name: impl text::IntoFragment<'a>,
        msg: Option<Msg>,
        side: Position,
    ) -> Element<'a, Msg> {
        let name = name.into_fragment();
        let face = button(ui::icon(glyph, 17.).width(18).height(18))
            .padding(7)
            .style(ui::ghost)
            .on_press_maybe(msg.clone());
        match msg {
            Some(msg) => {
                let key = name.to_string();
                ui::tip(self.stop(key, ui::ITEM, Stop::Send(msg), face), name, side)
            }
            None => ui::tip(face, name, side),
        }
    }

    pub fn view(&self) -> Element<'_, Msg> {
        self.stops.borrow_mut().clear();
        match self.tab {
            Tab::Home => self.home(),
            Tab::Wifi => self.wifi(),
            Tab::Bluetooth => self.bluetooth(),
        }
    }

    fn feedback(&self) -> Option<Element<'_, Msg>> {
        let (words, failed) = self.feedback?;
        let style = if failed { ui::bad } else { ui::warn };
        Some(ui::prose(words).size(13).width(Fill).style(style).into())
    }

    fn home(&self) -> Element<'_, Msg> {
        let mut page = column![self.tiles()].spacing(14);
        page = page.push(self.levels());
        if self.power.profiles.len() > 1 {
            page = page.push(self.profiles());
        }
        if let Some(song) = &self.media {
            page = page.push(self.song(song));
        }
        page = page.push(self.feedback());
        page.push(column![ui::divider(), self.footer()].spacing(8))
            .into()
    }

    fn tiles(&self) -> Element<'_, Msg> {
        struct Tile {
            key: &'static str,
            glyph: &'static str,
            on: bool,
            /// Nothing to switch: there is no answer from the hardware.
            dead: bool,
            name: String,
            tip: String,
            msg: Msg,
        }
        let mut tiles = vec![];
        if let Some(w) = &self.net.wifi {
            let mut tip = w.words().replace(", ", "\n");
            if w.blocked {
                tip = "비행기 모드".into();
            }
            tiles.push(Tile {
                key: "와이파이",
                glyph: w.glyph(),
                on: w.on,
                dead: w.device.is_empty(),
                name: w.name.clone(),
                tip,
                msg: Msg::Wifi,
            });
        }
        if let Some(b) = &self.blue {
            tiles.push(Tile {
                key: "블루투스",
                glyph: b.glyph(),
                on: b.on,
                dead: b.adapter.is_empty(),
                name: b.tied().next().map(|d| d.name.clone()).unwrap_or_default(),
                tip: b.words().replace(", ", "\n"),
                msg: Msg::Bluetooth,
            });
        }
        if let Some(w) = &self.net.wired {
            tiles.push(Tile {
                key: "유선",
                glyph: g::ETHERNET,
                on: w.on,
                dead: false,
                name: String::new(),
                tip: w.words(),
                msg: Msg::Action(Action::Network),
            });
        }
        tiles.push(Tile {
            key: "화면 모드",
            glyph: if self.dark { g::MOON } else { glyph::DAY },
            on: self.dark,
            dead: false,
            name: String::new(),
            tip: if self.dark { "밝게" } else { "어둡게" }.into(),
            msg: Msg::Action(Action::Theme(!self.dark)),
        });
        let named = tiles.iter().any(|t| !t.name.is_empty());
        let mut line = row![].spacing(8);
        for t in tiles {
            let face = ui::icon(t.glyph, 22.).width(52).height(52);
            let face = if t.dead { face.style(ui::faint) } else { face };
            let circle = button(face)
                .padding(0)
                .style(ui::round(t.on))
                .on_press(t.msg.clone());
            let circle = self.stop(t.key, 26., Stop::Send(t.msg), circle);
            let mut tile = column![ui::tip(circle, t.tip, Position::Bottom)]
                .spacing(6)
                .width(Fill)
                .align_x(Center);
            if named {
                let name = elide(&t.name, 11.5, ui::SANS, 76.);
                tile = tile.push(text(name).size(11.5).style(ui::dim));
            }
            line = line.push(tile);
        }
        line.into()
    }

    fn level<'a>(&self, lamp: bool, face: Element<'a, Msg>, words: String) -> Element<'a, Msg> {
        let value = self.slides[usize::from(lamp)].value.min(100);
        let least = if lamp { self.darkest() } else { 0 };
        let silent = !lamp && self.muted();
        let change = if lamp { Msg::Brightness } else { Msg::Volume };
        let rail = slider(least..=100, value.max(least), change)
            .height(24)
            .style(move |theme: &Theme, status| {
                let mut style = ui::rail(theme, status);
                if silent {
                    style.rail.backgrounds.0 = ui::Tone::of(theme).faint.into();
                }
                style
            });
        let rail = mouse_area(rail).on_scroll(move |delta| Msg::Roll(lamp, delta));
        let key = if lamp {
            "밝기 막대"
        } else {
            "소리 막대"
        };
        row![
            face,
            self.stop(key, 12., Stop::Slide(lamp), rail),
            text(words)
                .size(13)
                .width(38)
                .align_x(End)
                .style(if silent { ui::faint } else { ui::dim })
        ]
        .spacing(8)
        .align_y(Center)
        .into()
    }
    fn levels(&self) -> Element<'_, Msg> {
        let mut levels = column![].spacing(4);
        match &self.sound {
            Some(s) if !s.name.is_empty() => {
                let (muted, value) = (self.muted(), self.slides[0].value);
                let verb = if muted { "소리 켜기" } else { "음소거" };
                let face = self.small(
                    g::speaker(muted, value),
                    format!("{}\n{verb}", s.name),
                    Some(Msg::Action(Action::Mute)),
                    Position::Bottom,
                );
                levels = levels.push(self.level(false, face, format!("{value}%")));
            }
            _ => {
                levels = levels.push(
                    row![
                        ui::icon(g::speaker(true, 0), 17.)
                            .width(32)
                            .height(32)
                            .style(ui::faint),
                        text("소리 장치 없음").size(13).style(ui::dim)
                    ]
                    .spacing(8)
                    .align_y(Center),
                );
            }
        }
        let face = self.small(
            g::SUN,
            if self.panel.is_none() {
                "원격 화면 밝기\n가장 밝게"
            } else {
                "화면 밝기\n가장 밝게"
            },
            Some(Msg::Brightness(100)),
            Position::Bottom,
        );
        let value = self.slides[1].value;
        levels
            .push(self.level(true, face, format!("{value}%")))
            .into()
    }

    fn profiles(&self) -> Element<'_, Msg> {
        let count = self.power.profiles.len() as f32;
        let now = self.tuned.unwrap_or(&self.power.profile);
        // The track, its padding and the gaps are `ui::segments`'s; this fills the row.
        let wide = (WIDE - 6. - 2. * (count - 1.)) / count - 24.;
        let choices = PROFILES
            .iter()
            .filter(|(id, ..)| self.power.profiles.contains(id))
            .map(|(id, name, glyph)| {
                let msg = Msg::Action(Action::Profile(id));
                let face = ui::icon(*glyph, 17.).width(wide).height(20);
                let face = self.stop(*name, 5., Stop::Send(msg.clone()), face);
                (face, *name, *id == now, msg)
            });
        ui::segments(choices)
    }

    fn song<'a>(&'a self, m: &'a Media) -> Element<'a, Msg> {
        let art: Element<_> = match &m.art {
            Some(art) => widget::image(art.clone()).width(48).height(48).into(),
            None => container(ui::icon(g::MUSIC, 22.).style(ui::dim))
                .center(48)
                .style(|theme: &Theme| container::Style {
                    background: Some(ui::Tone::of(theme).hover.into()),
                    border: iced::border::rounded(8),
                    ..Default::default()
                })
                .into(),
        };
        // What the picture, the three keys and the gaps leave.
        let room = WIDE - 20. - 48. - 96. - 20.;
        let title = elide(&m.title, 14., ui::MEDIUM, room);
        let artist = elide(&m.artist, 12.5, ui::SANS, room);
        let mut about = column![text(title).size(14).font(ui::MEDIUM).style(ui::strong)].spacing(2);
        let mut full = elide(&m.title, 12.5, ui::SANS, WIDE - 20.);
        if !artist.is_empty() {
            about = about.push(text(artist).size(12.5).style(ui::dim));
            full = format!("{full}\n{}", elide(&m.artist, 12.5, ui::SANS, WIDE - 20.));
        }
        let about = ui::tip(container(about).width(Fill), full, Position::Top);
        let key = |glyph, name: &'static str, method, usable: bool| {
            let msg = usable.then_some(Msg::Track(method));
            self.small(glyph, name, msg, Position::Top)
        };
        let (glyph, name) = if m.playing {
            (g::PAUSE, "일시 정지")
        } else {
            (g::PLAY, "재생")
        };
        let keys = row![
            key(g::PREVIOUS, "이전 곡", "Previous", m.back),
            key(glyph, name, "PlayPause", true),
            key(g::NEXT, "다음 곡", "Next", m.next),
        ];
        let mut card = column![row![art, about, keys].spacing(10).align_y(Center)].spacing(10);
        if let Some(part) = m.part {
            card = card.push(ui::bar(f32::from(part) / 1000.));
        }
        ui::card(card).padding(10).into()
    }

    fn footer(&self) -> Element<'_, Msg> {
        let mut line = row![].align_y(Center);
        if let Some(b) = self.power.battery {
            line = line.push(
                row![
                    b.icon(false),
                    text(format!("{}%", b.charge)).size(13.5).font(ui::MEDIUM),
                    tail(b.outlook()),
                ]
                .padding([0, 7])
                .spacing(6)
                .align_y(Center),
            );
        }
        let go = |glyph, name: &'static str, msg| self.small(glyph, name, Some(msg), Position::Top);
        line.push(space::horizontal())
            .push(go(g::CAMERA, "화면 캡처", Msg::Capture))
            .push(go(g::WALLPAPER, "꾸미기", Msg::Wallpaper))
            .push(go(g::LOCK, "잠금", Msg::Lock))
            .push(go(g::GEAR, "설정", Msg::Settings))
            .into()
    }

    // ---- Wi-Fi and Bluetooth ----
    fn doing(&self, slot: usize, target: &str) -> bool {
        self.busy[slot]
            .as_ref()
            .is_some_and(|a| a.target() == target)
    }
    /// Back, title, search and switch. `power` is absent when it cannot be switched.
    fn head<'a>(
        &self,
        title: &'static str,
        slot: usize,
        on: bool,
        power: Option<fn(&Self, bool) -> Action>,
    ) -> Element<'a, Msg> {
        let switching = match &self.busy[slot] {
            Some(Action::WifiPower(to) | Action::BluePower(_, to)) => Some(*to),
            _ => None,
        };
        let turning = switching.is_some() || on && self.scanning.is_some();
        let find: Option<Element<_>> = if turning {
            Some(container(spinner(18.)).center(32).into())
        } else {
            on.then(|| self.small(g::REFRESH, "다시 찾기", Some(Msg::Scan), Position::Bottom))
        };
        let flip = power
            .filter(|_| switching.is_none())
            .map(|make| Msg::Action(make(self, !on)));
        let switch = toggler(switching.unwrap_or(on))
            .size(22)
            .style(ui::switch)
            .on_toggle_maybe(flip.clone().map(|msg| move |_| msg.clone()));
        let switch = match flip {
            Some(msg) => self.stop("켜고 끄기", 11., Stop::Send(msg), switch),
            None => switch.into(),
        };
        row![
            self.small(g::BACK, "뒤로", Some(Msg::Back), Position::Bottom),
            ui::title(title),
            space::horizontal(),
            find,
            switch
        ]
        .spacing(6)
        .align_y(Center)
        .into()
    }
    /// A whole-row button: what it is, its name, and how it stands.
    #[allow(clippy::too_many_arguments)]
    fn entry<'a>(
        &self,
        slot: usize,
        key: &str,
        glyph: &'static str,
        name: &str,
        on: bool,
        extra: Option<Element<'a, Msg>>,
        taken: f32,
        action: Action,
    ) -> Element<'a, Msg> {
        let working = self.doing(slot, key);
        // Padding, glyph, and the check mark or spinner.
        let room = WIDE - 20. - 29. - if on || working { 26. } else { 0. } - taken;
        let short = elide(name, 14., ui::SANS, room);
        let cut = short != name;
        let end: Option<Element<_>> = if working {
            Some(spinner(16.))
        } else {
            on.then(|| ui::icon(g::CHECK, 17.).style(ui::accent).into())
        };
        let label = text(short).size(14).wrapping(text::Wrapping::None);
        let face = button(
            row![
                ui::icon(glyph, 18.)
                    .width(20)
                    .style(if on { ui::accent } else { ui::dim }),
                container(label).width(Fill).clip(true),
                extra,
                end
            ]
            .spacing(9)
            .align_y(Center)
            .height(24),
        )
        .width(Fill)
        .padding([8, 10])
        .style(ui::pick(on));
        let msg = Msg::Action(action);
        // Rows stay lively while searching, and rest while one of them is being worked on.
        let face: Element<_> = if self.busy[slot].is_none() {
            let face = face.on_press(msg.clone());
            self.stop(format!("row {key}"), ui::ITEM, Stop::Send(msg), face)
        } else if working {
            face.on_press(Msg::Key(Step::Less)).into()
        } else {
            face.into()
        };
        if cut {
            ui::tip(face, name.to_owned(), Position::Top)
        } else {
            face
        }
    }
    fn page_of<'a>(
        &'a self,
        head: Element<'a, Msg>,
        words: Option<(&'static str, bool)>,
        body: Option<Element<'a, Msg>>,
    ) -> Element<'a, Msg> {
        // In line with the text of the rows.
        let inset = |words| container(words).padding([0, 10]);
        let words = words.map(|(words, warn)| {
            let style = if warn { ui::warn } else { ui::dim };
            inset(ui::prose(words).size(13).width(Fill).style(style).into())
        });
        // Below the list: what asks to be pressed again must not move.
        let feedback = self.feedback().filter(|_| self.asking.is_none());
        column![head, words, body, feedback.map(inset)]
            .spacing(10)
            .into()
    }
    fn listing<'a>(list: widget::Column<'a, Msg>) -> Element<'a, Msg> {
        container(ui::scrolling(list).id(LIST))
            .max_height(360)
            .into()
    }

    fn wifi(&self) -> Element<'_, Msg> {
        let none = Wifi::default();
        let w = self.net.wifi.as_ref().unwrap_or(&none);
        let usable = !w.device.is_empty() && !w.blocked;
        let head = self.head(
            "와이파이",
            NET,
            w.on,
            usable.then_some(|_, on| Action::WifiPower(on)),
        );
        if let Some((_, spot)) = &self.asking {
            return self.page_of(head, None, Some(self.question(spot)));
        }
        let words = match w {
            _ if w.device.is_empty() => Some((
                "와이파이 칩이 멈췄습니다. 노트북을 끄고 전원선을 뺀 뒤 전원 단추를 30초 누르고 다시 켜 보세요.",
                true,
            )),
            _ if w.blocked => Some((BLOCKED, true)),
            _ if !w.on => Some(("꺼져 있습니다", false)),
            _ if !w.around.is_empty() => None,
            _ if self.scanning.is_some() => Some(("찾는 중", false)),
            _ => Some(("주변에 와이파이가 없습니다", false)),
        };
        let bar = beside(w.around.len());
        let mut list = column![].spacing(2);
        for spot in &w.around {
            let action = match spot.lock {
                _ if spot.now => Action::Leave(w.device.clone()),
                Lock::Other if spot.saved.is_none() => Action::Network,
                _ => Action::Join(w.device.clone(), spot.clone()),
            };
            let locked = spot.lock != Lock::Open;
            let key = if spot.now && self.doing(NET, "") && self.leaving() {
                ""
            } else {
                &spot.name
            };
            list = list.push(self.entry(
                NET,
                key,
                g::signal(spot.strength, false),
                &spot.name,
                spot.now,
                locked.then(|| ui::icon(g::LOCK, 13.).style(ui::dim).into()),
                bar + if locked { 22. } else { 0. },
                action,
            ));
        }
        let list = (w.on && !w.around.is_empty()).then(|| Self::listing(list));
        let editor = Msg::Action(Action::Network);
        let more = button(
            row![
                ui::icon(g::GEAR, 17.).width(20).style(ui::dim),
                text("네트워크 설정").size(14)
            ]
            .spacing(9)
            .align_y(Center)
            .height(24),
        )
        .width(Fill)
        .padding([8, 10])
        .style(ui::ghost)
        .on_press(editor.clone());
        let more = self.stop("네트워크 설정", ui::ITEM, Stop::Send(editor), more);
        let body = column![list, ui::divider(), more].spacing(6);
        self.page_of(head, words, Some(body.into()))
    }
    fn leaving(&self) -> bool {
        matches!(self.busy[NET], Some(Action::Leave(_)))
    }

    fn question<'a>(&'a self, spot: &'a Spot) -> Element<'a, Msg> {
        let ready = !self.password.0.is_empty();
        let field = text_input("암호", &self.password.0)
            .id(PASSWORD)
            .secure(true)
            .on_input(|v| Msg::Password(Password(v)))
            .on_submit(Msg::Submit)
            .padding([9, 12])
            .size(14)
            .style(ui::field);
        self.stops.borrow_mut().push((PASSWORD.into(), Stop::Field));
        let choose = |words: &'static str, msg: Msg, solid: bool, usable: bool| {
            let face = ui::push(words, usable.then(|| msg.clone()));
            let face = if solid { face.style(ui::solid) } else { face };
            if usable {
                self.stop(words, ui::ITEM, Stop::Send(msg), face)
            } else {
                face.into()
            }
        };
        ui::card(
            column![
                row![
                    ui::icon(g::signal(spot.strength, true), 18.).style(ui::dim),
                    text(elide(&spot.name, 14.5, ui::MEDIUM, WIDE - 51.))
                        .size(14.5)
                        .font(ui::MEDIUM)
                ]
                .spacing(9)
                .align_y(Center),
                field,
                self.feedback(),
                row![
                    space::horizontal(),
                    choose("취소", Msg::Cancel, false, true),
                    choose("연결", Msg::Submit, true, ready),
                ]
                .spacing(8)
            ]
            .spacing(12),
        )
        .into()
    }

    fn bluetooth(&self) -> Element<'_, Msg> {
        let none = Blue::default();
        let b = self.blue.as_ref().unwrap_or(&none);
        let usable = !b.adapter.is_empty() && !b.blocked;
        let head = self.head(
            "블루투스",
            BLUE,
            b.on,
            usable.then_some(|c: &Self, on| {
                let home = c.blue.as_ref().map(|b| b.adapter.clone());
                Action::BluePower(home.unwrap_or_default(), on)
            }),
        );
        if self.pairing.is_some() {
            return self.page_of(head, None, Some(self.pairing_card()));
        }
        let words = match b {
            _ if b.blocked => Some((BLOCKED, true)),
            _ if b.adapter.is_empty() => Some(("블루투스가 응답하지 않습니다", true)),
            _ if !b.on => Some(("꺼져 있습니다", false)),
            _ if !b.gears.is_empty() => None,
            _ if self.scanning.is_some() => Some(("찾는 중", false)),
            _ => Some(("주변에 기기가 없습니다", false)),
        };
        let mut list = column![].spacing(2);
        let mut known = true;
        for d in &b.gears {
            let ours = d.paired || d.on;
            if known && !ours {
                known = false;
                list = list.push(container(ui::heading("새 기기")).padding(iced::Padding {
                    top: 8.,
                    bottom: 4.,
                    left: 10.,
                    right: 0.,
                }));
            }
            let path = d.path.clone();
            let action = match d {
                _ if d.on => Action::Untie(path),
                _ if d.paired => Action::Tie(path),
                _ => Action::Pair(path),
            };
            let forget = (d.paired && !d.on && self.busy[BLUE].is_none()).then(|| {
                let action = Action::Forget(b.adapter.clone(), d.path.clone());
                let sure = self
                    .confirmation
                    .as_ref()
                    .is_some_and(|(old, _)| old.same(&action));
                let msg = Msg::Action(action);
                let face = ui::icon(g::TRASH, 16.).width(18).height(24);
                let face = button(face.style(if sure { ui::bad } else { ui::dim }))
                    .padding([8, 7])
                    .style(ui::ghost)
                    .on_press(msg.clone());
                let key = format!("row {} forget", d.path);
                let face = self.stop(key, ui::ITEM, Stop::Send(msg), face);
                ui::tip(face, "이 기기 지우기", Position::Top)
            });
            let charge = d.battery.map(|n| tail(format!("{n}%")).into());
            let taken = beside(b.gears.len())
                + if forget.is_some() { 34. } else { 0. }
                + if charge.is_some() { 40. } else { 0. };
            let entry = self.entry(
                BLUE,
                &d.path,
                glyph::device(&d.kind),
                &d.name,
                d.on,
                charge,
                taken,
                action,
            );
            list = list.push(row![entry, forget].spacing(2).align_y(Center));
        }
        let body = (!b.gears.is_empty()).then(|| Self::listing(list));
        self.page_of(head, words, body)
    }
    fn pairing_card(&self) -> Element<'_, Msg> {
        let choose = |words: &'static str, yes: bool| {
            let msg = Msg::Answer(yes);
            let face = ui::push(words, Some(msg.clone()));
            let face = if yes { face.style(ui::solid) } else { face };
            self.stop(words, ui::ITEM, Stop::Send(msg), face)
        };
        let (words, code, confirm) = match &self.code {
            Some((code, true)) => ("기기에 같은 번호가 보이나요?", Some(code), true),
            Some((code, false)) => ("기기에서 이 번호를 입력하세요", Some(code), false),
            None => ("기기의 응답을 기다리는 중", None, false),
        };
        let code = code.map(|c| {
            container(text(c.as_str()).size(28).font(ui::MEDIUM).style(ui::strong)).center_x(Fill)
        });
        let wait = code.is_none().then(|| spinner(16.));
        ui::card(
            column![
                row![wait, text(words).size(14)].spacing(9).align_y(Center),
                code,
                row![
                    space::horizontal(),
                    choose("취소", false),
                    confirm.then(|| choose("같습니다", true)),
                ]
                .spacing(8)
            ]
            .spacing(12),
        )
        .into()
    }
}

// ---- pairing -------------------------------------------------------------------------
// Registered only for a pairing started here, and never as the system's default agent.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum Refusal {
    #[zbus(error)]
    Bus(zbus::Error),
    Rejected(String),
    Canceled(String),
}
struct PairAgent {
    owner: String,
    device: String,
    ui: mpsc::Sender<Msg>,
    answer: watch::Receiver<Option<bool>>,
}

impl PairAgent {
    fn verify(&self, header: &Header<'_>, path: &ObjectPath<'_>) -> Result<(), Refusal> {
        if header.sender().map(|name| name.as_str()) == Some(&self.owner)
            && path.as_str() == self.device
        {
            Ok(())
        } else {
            Err(Refusal::Rejected("Unexpected pairing request".into()))
        }
    }

    async fn show(&self, value: String, confirm: bool) -> Result<(), Refusal> {
        self.ui
            .clone()
            .send(Msg::PairCode(value, confirm))
            .await
            .map_err(|_| Refusal::Canceled("Closed".into()))
    }
    async fn prompt(&self, value: String, confirm: bool) -> Result<(), Refusal> {
        let mut answer = self.answer.clone();
        if answer.borrow().is_some() {
            return Err(Refusal::Canceled("Pairing ended".into()));
        }
        self.show(value, confirm).await?;
        if confirm && (answer.changed().await.is_err() || *answer.borrow() != Some(true)) {
            return Err(Refusal::Rejected("Pairing rejected".into()));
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
    ) -> Result<(), Refusal> {
        self.verify(&header, &device)?;
        self.prompt(format!("{passkey:06}"), true).await
    }

    async fn display_passkey(
        &self,
        #[zbus(header)] header: Header<'_>,
        device: ObjectPath<'_>,
        passkey: u32,
        _entered: u16,
    ) -> Result<(), Refusal> {
        self.verify(&header, &device)?;
        self.prompt(format!("{passkey:06}"), false).await
    }

    async fn display_pin_code(
        &self,
        #[zbus(header)] header: Header<'_>,
        device: ObjectPath<'_>,
        pincode: String,
    ) -> Result<(), Refusal> {
        self.verify(&header, &device)?;
        self.prompt(pincode.chars().take(16).collect(), false).await
    }

    /// Old devices without keys or a screen nearly always use this one.
    async fn request_pin_code(
        &self,
        #[zbus(header)] header: Header<'_>,
        device: ObjectPath<'_>,
    ) -> Result<String, Refusal> {
        self.verify(&header, &device)?;
        Ok("0000".into())
    }

    fn request_passkey(&self, _device: ObjectPath<'_>) -> Result<u32, Refusal> {
        Err(Refusal::Rejected("Not supported".into()))
    }
    fn request_authorization(&self, _device: ObjectPath<'_>) -> Result<(), Refusal> {
        Err(Refusal::Rejected("Not supported".into()))
    }
    fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: String) -> Result<(), Refusal> {
        Err(Refusal::Rejected("Not supported".into()))
    }

    async fn cancel(&self) {
        let _ = self.show(String::new(), false).await;
    }
    fn release(&self) {}
}

async fn pair(
    path: &str,
    ui: mpsc::Sender<Msg>,
    mut answer: watch::Receiver<Option<bool>>,
) -> zbus::Result<()> {
    let bus = Connection::system().await?;
    let owner = zbus::fdo::DBusProxy::new(&bus)
        .await?
        .get_name_owner(BLUEZ.try_into()?)
        .await?;
    let agent = PairAgent {
        owner: owner.to_string(),
        device: path.into(),
        ui,
        answer: answer.clone(),
    };
    let endpoint = ObjectPath::try_from("/org/niri/desktop/Pairing")?;
    bus.object_server().at(endpoint.clone(), agent).await?;
    let manager = zbus::Proxy::new(&bus, BLUEZ, "/org/bluez", "org.bluez.AgentManager1").await?;
    let device = zbus::Proxy::new(&bus, BLUEZ, path, DEVICE).await?;
    manager
        .call_method("RegisterAgent", &(&endpoint, "DisplayYesNo"))
        .await?;
    let result = tokio::select! {
        _ = answer.wait_for(|reply| *reply == Some(false)) => None,
        // Long enough to type a number on a keyboard that is being paired.
        () = sleep(Duration::from_secs(70)) => None,
        result = device.call_method("Pair", &()) => Some(result),
    };
    if result.is_none() {
        let _ = device.call_method("CancelPairing", &()).await;
    }
    let _ = manager.call_method("UnregisterAgent", &endpoint).await;
    result.ok_or_else(|| zbus::Error::Failure("Pairing cancelled".into()))??;
    // From now on it reconnects by itself when it is switched on.
    let _ = set(&bus, (BLUEZ, path, DEVICE), "Trusted", true).await;
    tie(path).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use mouse::ScrollDelta::{Lines, Pixels};

    fn props<const N: usize>(list: [(&str, Value<'static>); N]) -> Props {
        list.into_iter()
            .map(|(k, v)| (k.to_owned(), v.try_to_owned().unwrap()))
            .collect()
    }
    fn tree<const N: usize>(list: [(&str, &str, Props); N]) -> Tree {
        let mut tree = Tree::new();
        for (path, side, props) in list {
            let path = OwnedObjectPath::try_from(path).unwrap();
            tree.entry(path).or_default().insert(side.into(), props);
        }
        tree
    }
    fn object(path: &'static str) -> Value<'static> {
        ObjectPath::try_from(path).unwrap().into()
    }
    fn radio(name: &[u8], strength: u8, rsn: u32, flags: u32) -> Props {
        props([
            ("Ssid", name.to_vec().into()),
            ("Strength", strength.into()),
            ("WpaFlags", 0u32.into()),
            ("RsnFlags", rsn.into()),
            ("Flags", flags.into()),
        ])
    }
    fn spot(name: &str) -> Spot {
        Spot {
            name: name.into(),
            raw: name.into(),
            path: "/ap".into(),
            strength: 70,
            lock: Lock::Key,
            saved: None,
            now: false,
        }
    }
    fn song(player: &str, playing: bool) -> Media {
        let status = if playing { "Playing" } else { "Paused" };
        let about = HashMap::from([("xesam:title", Value::from("Song"))]);
        let p = props([
            ("PlaybackStatus", status.into()),
            ("Metadata", about.into()),
        ]);
        parse_media(player, &p).unwrap()
    }
    fn speaker(level: u8) -> News {
        News::Sound(Some(Sound {
            level,
            muted: false,
            name: "스피커".into(),
        }))
    }
    /// A panel that is only connected through the air.
    fn wireless() -> Control {
        let mut c = Control::new();
        c.net.wifi = Some(Wifi {
            device: "/wlan".into(),
            on: true,
            name: "home".into(),
            ip: "10.0.0.2".into(),
            strength: 90,
            ..Default::default()
        });
        c
    }
    fn tell(c: &mut Control, news: News) {
        let _ = c.update(Msg::News(Box::new(news)));
    }

    #[test]
    fn networks_are_ranked_and_recognised_by_their_raw_name() {
        let home = HashMap::from([("address", Value::from("192.168.0.41"))]);
        let all = [
            object("/a1"),
            object("/a2"),
            object("/a3"),
            object("/a4"),
            object("/a5"),
            object("/a6"),
        ]
        .map(|p| ObjectPath::try_from(p).unwrap());
        let mut found = tree([
            ("/nm", NM, props([("WirelessEnabled", true.into())])),
            (
                "/wlan",
                NM_DEVICE,
                props([
                    ("DeviceType", 2u32.into()),
                    ("State", 100u32.into()),
                    ("Ip4Config", object("/ip")),
                ]),
            ),
            (
                "/wlan",
                NM_WIRELESS,
                props([
                    ("AccessPoints", all.to_vec().into()),
                    ("ActiveAccessPoint", object("/a2")),
                ]),
            ),
            (
                "/ip",
                NM_ADDRESS,
                props([("AddressData", vec![home].into())]),
            ),
            ("/a1", NM_SPOT, radio(b"strong", 95, 0x100, 1)),
            ("/a2", NM_SPOT, radio(b"here", 34, 0x400, 1)),
            ("/a3", NM_SPOT, radio(b"strong", 50, 0x100, 1)),
            ("/a4", NM_SPOT, radio(b"known", 20, 0x200, 1)),
            ("/a5", NM_SPOT, radio(b"\xbf\xbe", 60, 0, 0)),
            ("/a6", NM_SPOT, radio(b"\0\0", 99, 0, 1)),
        ]);
        let saved = HashMap::from([(b"known".to_vec(), "/saved/7".to_owned())]);
        let spelled = HashMap::from([(b"\xbf\xbe".to_vec(), "옛".to_owned())]);
        let net = parse_net(&found, &saved, &spelled).unwrap();
        let wifi = net.wifi.unwrap();
        assert_eq!(
            (&*wifi.name, wifi.strength, &*wifi.ip),
            ("here", 34, "192.168.0.41")
        );
        let names: Vec<_> = wifi.around.iter().map(|s| &*s.name).collect();
        assert_eq!(names, ["here", "known", "strong", "옛"]);
        // The strongest radio of a network stands for it.
        assert_eq!(wifi.around[2].path, "/a1");
        assert_eq!(wifi.around[1].saved.as_deref(), Some("/saved/7"));
        let locks: Vec<_> = wifi.around.iter().map(|s| s.lock).collect();
        assert_eq!(locks, [Lock::Key, Lock::Other, Lock::Key, Lock::Open]);

        // Leaving: no name and no address, although the card still mentions the radio.
        let device = OwnedObjectPath::try_from("/wlan").unwrap();
        let sides = found.get_mut(&device).unwrap().get_mut(NM_DEVICE).unwrap();
        sides.extend(props([("State", 110u32.into())]));
        let wifi = parse_net(&found, &saved, &spelled).unwrap().wifi.unwrap();
        assert!(wifi.name.is_empty() && wifi.ip.is_empty() && !wifi.joining);
    }

    #[tokio::test]
    async fn old_routers_are_spelled() {
        let raw = b"\xbf\xbe\xb3\xaf\xb0\xf8\xc0\xaf\xb1\xe2";
        assert_eq!(spell(raw).await.as_deref(), Some("옛날공유기"));
    }

    #[test]
    fn bluetooth_order_and_strangers() {
        let gear = |name: Option<&'static str>, paired: bool, on: bool, near: i16| {
            let mut p = props([
                ("Alias", name.unwrap_or("AA-BB").into()),
                ("Adapter", object("/hci0")),
                ("Paired", paired.into()),
                ("Connected", on.into()),
                ("RSSI", near.into()),
            ]);
            p.extend(name.map(|n| ("Name".to_owned(), Value::from(n).try_to_owned().unwrap())));
            p
        };
        let found = tree([
            ("/hci0", ADAPTER, props([("Powered", true.into())])),
            ("/d1", DEVICE, gear(Some("far"), false, false, -90)),
            ("/d2", DEVICE, gear(Some("near"), false, false, -40)),
            ("/d3", DEVICE, gear(None, false, false, -30)),
            ("/d4", DEVICE, gear(Some("keys"), true, false, -95)),
            ("/d5", DEVICE, gear(Some("phones"), true, true, -50)),
            (
                "/d5",
                "org.bluez.Battery1",
                props([("Percentage", 70u8.into())]),
            ),
        ]);
        let names = |blue: &Blue| {
            blue.gears
                .iter()
                .map(|d| d.name.clone())
                .collect::<Vec<_>>()
        };
        let blue = parse_blue(&found, true).unwrap();
        assert_eq!(names(&blue), ["phones", "keys", "near", "far"]);
        assert_eq!(blue.words(), "phones 70%");
        // A closed panel only cares about what is connected.
        assert_eq!(names(&parse_blue(&found, false).unwrap()), ["phones"]);
        assert!(parse_blue(&Tree::new(), true).is_none());
    }

    #[test]
    fn battery_words_and_warnings() {
        let battery = |charge: f64, state: u32, key: &'static str, seconds: i64| {
            let p = props([
                ("IsPresent", true.into()),
                ("Percentage", charge.into()),
                ("State", state.into()),
                (key, seconds.into()),
            ]);
            parse_battery(&p).unwrap()
        };
        let b = battery(84.6, 2, "TimeToEmpty", 11_400);
        assert_eq!(b.words(), "배터리 85%, 3시간 10분 남음");
        assert_eq!(battery(30., 2, "TimeToEmpty", 0).words(), "배터리 30%");
        assert_eq!(
            battery(62., 1, "TimeToFull", 3600).outlook(),
            "완충까지 1시간"
        );
        assert_eq!(battery(100., 4, "TimeToFull", 0).outlook(), "완충됨");
        // "Will not charge" means that it is plugged in.
        assert_eq!(battery(80., 5, "TimeToFull", 0).state, Charge::Plugged);
        let level = |charge, state| battery(charge, state, "TimeToEmpty", 0).level();
        assert_eq!(level(15., 2), Level::Empty);
        assert_eq!(level(16., 2), Level::Low);
        assert_eq!(level(31., 2), Level::Fine);
        assert_eq!(level(5., 1), Level::Fine);
        assert!(parse_battery(&props([("IsPresent", false.into())])).is_none());
    }

    #[test]
    fn sound_is_read_and_named() {
        assert_eq!(parse_volume("Volume: 0.45"), Some((45, false)));
        assert_eq!(parse_volume("Volume: 1.20 [MUTED]"), Some((120, true)));
        assert_eq!(parse_volume(""), None);
        let sinks = serde_json::json!([
            {"name": "a", "description": "500 Series Chipset Family HD Audio Speaker"},
            {"name": "b", "description": "QCY H3 Pro"},
        ]);
        assert_eq!(sink_name("a", &sinks), "스피커");
        assert_eq!(sink_name("b", &sinks), "QCY H3 Pro");
        assert_eq!(sink_name("niri_rdp", &sinks), "맥에서 나는 소리");
        assert_eq!(sink_name("auto_null", &sinks), "");
    }

    #[test]
    fn songs_are_parsed_and_chosen() {
        let about = HashMap::from([
            ("xesam:title", Value::from("  Spring\n Day ")),
            ("xesam:artist", vec!["A", "B"].into()),
            ("mpris:length", 200_000_000u64.into()),
            ("mpris:artUrl", "file:///tmp/my%20art.png".into()),
        ]);
        let p = props([
            ("PlaybackStatus", "Playing".into()),
            ("Metadata", about.into()),
            ("Position", 50_000_000i64.into()),
            ("CanGoNext", false.into()),
        ]);
        let m = parse_media("org.mpris.MediaPlayer2.x", &p).unwrap();
        assert_eq!(
            (&*m.title, &*m.artist, m.part),
            ("Spring Day", "A, B", Some(250))
        );
        assert_eq!(m.cover, Some("/tmp/my art.png".into()));
        assert!(m.back && !m.next);
        // An idle browser is not a song.
        let idle = props([("PlaybackStatus", "Paused".into())]);
        assert!(parse_media("org.mpris.MediaPlayer2.x", &idle).is_none());

        let all = || vec![song("c", true), song("a", false), song("b", true)];
        assert_eq!(choose(all(), "a").unwrap().player, "b");
        assert_eq!(choose(all(), "c").unwrap().player, "c");
        let paused = vec![song("a", false), song("b", false)];
        assert_eq!(choose(paused, "b").unwrap().player, "b");
    }

    #[test]
    fn covers_are_local_small_and_round() {
        assert_eq!(local("https://example.com/a.png"), None);
        assert_eq!(local("file:///a%2"), None);
        assert_eq!(local("file://host/a%ED%95%9C"), Some("/a한".into()));
        let file = std::env::temp_dir().join(format!("niri-cover-{}.png", std::process::id()));
        let picture = image::RgbaImage::from_pixel(400, 200, image::Rgba([9, 9, 9, 255]));
        picture.save(&file).unwrap();
        let art = load_art(&file);
        fs::remove_file(&file).unwrap();
        let Some(Handle::Rgba {
            width,
            height,
            pixels,
            ..
        }) = art
        else {
            panic!("no picture")
        };
        assert_eq!((width, height), (ART, ART));
        let middle = (ART * ART / 2 + ART / 2) as usize * 4;
        assert_eq!((pixels[3], pixels[middle + 3]), (0, 255));
        assert!(load_art(&std::env::temp_dir()).is_none());
    }

    #[test]
    fn own_screen_must_show_something() {
        let screen = |name: &str, mode: Json| serde_json::json!({name: {"current_mode": mode}});
        assert!(own_screen(&screen("eDP-1", 0.into())));
        assert!(!own_screen(&screen("eDP-1", Json::Null)));
        assert!(!own_screen(&screen("HEADLESS-1", 0.into())));
        assert!(!own_screen(&Json::Null));
    }

    #[test]
    fn one_notch_counts_once() {
        let mut w = Wheel::default();
        // A mouse: the line, then the same notch again in pixels.
        let notch = [
            Pixels { x: 0., y: 0. },
            Lines { x: 0., y: 1. },
            Pixels { x: 0., y: 15. },
        ];
        let total: f32 = (0..3).flat_map(|_| notch).map(|d| w.turn(d)).sum();
        assert_eq!(total, 3.);
        // A touchpad: pixels only.
        let mut w = Wheel::default();
        let total: f32 = (0..10).map(|_| w.turn(Pixels { x: 0., y: -6. })).sum();
        assert_eq!(total, -3.);
    }

    #[tokio::test]
    async fn slider_writes_once_and_then_the_last_value() {
        let mut c = Control::new();
        tell(&mut c, speaker(40));
        for _ in 0..3 {
            let _ = c.update(Msg::Wheel(Lines { x: 0., y: 1. }));
        }
        assert_eq!(c.status().words.lines().last(), Some("소리 55%"));
        // The first write runs, the others wait as one.
        assert!(c.slides[0].writing && c.slides[0].fresh);
        let _ = c.update(Msg::Finished(Action::Sound(45), Ok(())));
        assert!(c.slides[0].writing && !c.slides[0].fresh);
        // Old answers must not pull the slider back.
        tell(&mut c, speaker(45));
        assert_eq!(c.slides[0].value, 55);
        let early = c.slides[0].serial - 1;
        let _ = c.update(Msg::Finished(Action::Sound(55), Ok(())));
        let _ = c.update(Msg::Settle(false, early));
        assert!(c.slides[0].held);
        let _ = c.update(Msg::Settle(false, early + 1));
        tell(&mut c, speaker(70));
        assert_eq!(c.slides[0].value, 70);
        // Louder than full stays, but the wheel never goes there.
        tell(&mut c, speaker(98));
        let _ = c.update(Msg::Wheel(Lines { x: 0., y: 1. }));
        assert_eq!(c.slides[0].value, 100);
    }

    #[test]
    fn charging_icon_only_fills_to_the_reported_percentage() {
        use iced::advanced::{Layout, layout::Limits, renderer::Headless, widget::Tree};
        use iced::{Rectangle, Size};
        for percentage in [false, true] {
            let width = if percentage { 27 } else { 18 };
            let height = if percentage { 14 } else { 10 };
            let size = Size::new(width as f32, height as f32);
            let sample = |charge| {
                let b = Battery {
                    charge,
                    state: Charge::Filling,
                    minutes: 0,
                };
                let mut icon = b.icon::<Msg>(percentage);
                let mut r = iced::Renderer::new(ui::SANS, 15.into());
                let mut tree = Tree::new(icon.as_widget());
                let node =
                    icon.as_widget_mut()
                        .layout(&mut tree, &r, &Limits::new(Size::ZERO, size));
                icon.as_widget().draw(
                    &tree,
                    &mut r,
                    &Theme::Dark,
                    &Default::default(),
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &Rectangle::with_size(size),
                );
                let pixels = r.screenshot(Size::new(width, height), 1., iced::Color::BLACK);
                // Sample the first interior row, clear of the label and rounded corners.
                let row = &pixels.as_chunks::<4>().0[width as usize..];
                [row[4], row[width as usize - 8]]
            };
            let [left, right] = sample(50);
            assert_ne!(left, right);
            assert_eq!(sample(0), [right, right]);
            assert_eq!(sample(100), [left, left]);
        }
    }

    #[test]
    fn battery_percentage_fits_in_the_existing_status_slot() {
        let mut c = Control::new();
        let size = |s: Status, enabled| ui::natural(s.icons::<Msg>(enabled), f32::INFINITY);
        let bare = size(c.status(), false);
        assert_eq!(size(c.status(), true), bare);
        for charge in 0..=100 {
            c.power.battery = Some(Battery {
                charge,
                state: Charge::Draining,
                minutes: 0,
            });
            let normal = size(c.status(), false);
            assert_eq!(normal.width, bare.width + 25.);
            assert_eq!(size(c.status(), true), normal);
        }
    }

    #[test]
    fn wifi_arcs_follow_the_network_list_and_keep_their_slot() {
        let mut c = wireless();
        let size = |s: &Status| ui::natural(s.icons::<Msg>(true), f32::INFINITY);
        let slot = size(&Control::new().status());
        for (strength, arcs) in [
            (0, 0),
            (30, 0),
            (31, 1),
            (55, 1),
            (56, 2),
            (78, 2),
            (79, 3),
            (100, 3),
        ] {
            c.net.wifi.as_mut().unwrap().strength = strength;
            let status = c.status();
            assert_eq!(
                status.icons,
                [BarIcon::Wifi(WifiSignal::Connected(strength))]
            );
            assert_eq!(g::signal_arcs(strength), arcs);
            assert_eq!(size(&status), slot);
        }
        c.net.wifi.as_mut().unwrap().ip.clear();
        assert_eq!(c.status().icons, [BarIcon::Wifi(WifiSignal::Limited)]);
        c.net.wifi.as_mut().unwrap().name.clear();
        assert_eq!(c.status().icons, [BarIcon::Wifi(WifiSignal::Disconnected)]);
        c.net.wifi.as_mut().unwrap().on = false;
        assert_eq!(c.status().icons, [BarIcon::Wifi(WifiSignal::Off)]);
        assert_eq!(size(&c.status()), slot);
    }

    #[test]
    fn status_has_a_line_for_every_icon() {
        let mut c = Control::new();
        let s = c.status();
        assert_eq!((s.icons.len(), &*s.words), (1, "연결 안 됨"));
        assert_eq!(s.battery, None);
        assert!(s.media.is_none());
        c = wireless();
        c.net.wired = Some(Wire {
            on: true,
            ip: "10.0.0.1".into(),
        });
        c.blue = Some(Blue {
            adapter: "/hci0".into(),
            on: true,
            ..Default::default()
        });
        c.power.battery = Some(Battery {
            charge: 9,
            state: Charge::Draining,
            minutes: 12,
        });
        c.media = Some(song("x", false));
        tell(&mut c, speaker(40));
        let _ = c.update(Msg::Action(Action::Mute));
        let s = c.status();
        let words = "유선 10.0.0.1\nhome 90%, 10.0.0.2\n블루투스\n음소거\n배터리 9%, 12분 남음";
        assert_eq!(s.words, words);
        assert_eq!(s.battery.unwrap().charge, 9);
        assert!(matches!(
            s.icons.as_slice(),
            [
                BarIcon::Glyph(g::ETHERNET, Level::Fine),
                BarIcon::Wifi(WifiSignal::Connected(90)),
                BarIcon::Glyph(_, Level::Fine),
                BarIcon::Glyph(_, Level::Off),
            ]
        ));
        assert_eq!(s.battery.unwrap().level(), Level::Empty);
        assert!(matches!(s.media, Some((false, name, Msg::Track("PlayPause"))) if name == "Song"));
        // Radios that are off, or a chip that is stuck, are not worth a place.
        c.blue.as_mut().unwrap().on = false;
        c.net.wifi = Some(Wifi::default());
        assert_eq!(c.status().icons.len(), 2);
    }

    #[test]
    fn cutting_the_only_link_asks_first() {
        let mut c = wireless();
        let off = || Msg::Action(Action::WifiPower(false));
        let _ = c.update(off());
        assert!(c.confirmation.is_some() && c.busy[NET].is_none());
        let _ = c.update(off());
        assert!(c.confirmation.is_none() && c.busy[NET].is_some());
        // With a cable, or in front of the laptop, nothing is lost.
        for local in [true, false] {
            let mut c = wireless();
            if local {
                c.panel = Some(("panel".into(), 50));
            } else {
                c.net.wired = Some(Wire {
                    on: true,
                    ip: String::new(),
                });
            }
            let _ = c.update(off());
            assert!(c.busy[NET].is_some());
        }
    }

    #[test]
    fn radios_wait_for_themselves_only() {
        let mut c = Control::new();
        let _ = c.update(Msg::Action(Action::Tie("/d1".into())));
        let _ = c.update(Msg::Action(Action::Tie("/d2".into())));
        assert!(c.doing(BLUE, "/d1") && !c.doing(BLUE, "/d2"));
        let _ = c.update(Msg::Action(Action::WifiPower(true)));
        let _ = c.update(Msg::Action(Action::Profile("balanced")));
        assert!(c.busy[NET].is_some() && c.tuned == Some("balanced"));
        // A refusal puts the old profile back.
        let refused = Msg::Finished(Action::Profile("balanced"), Err(DENIED));
        let _ = c.update(refused);
        assert_eq!(c.tuned, None);
        let _ = c.update(Msg::Finished(Action::Tie("/d1".into()), Ok(())));
        assert!(c.busy[BLUE].is_none() && c.busy[NET].is_some());
    }

    #[tokio::test]
    async fn wrong_password_asks_again() {
        let mut c = Control::new();
        c.net.wifi = Some(Wifi {
            on: true,
            device: "/wlan".into(),
            ..Default::default()
        });
        let _ = c.update(Msg::Wifi);
        let join = || Action::Join("/wlan".into(), spot("cafe"));
        let _ = c.update(Msg::Action(join()));
        assert!(c.asking.is_some() && c.busy[NET].is_none());
        let _ = c.update(Msg::Password(Password("wrong".into())));
        assert!(!format!("{:?}", Msg::Password(c.password.clone())).contains("wrong"));
        let _ = c.update(Msg::Submit);
        assert!(c.asking.is_none() && c.busy[NET].is_some() && c.password.0.is_empty());
        let _ = c.update(Msg::Finished(join(), Err(WRONG)));
        assert!(c.asking.is_some() && c.feedback == Some((WRONG, true)));
        // Escape ends the question before it closes the panel.
        assert!(c.escape() && !c.escape());
        assert_eq!(c.page(), Some("wifi"));
    }

    #[test]
    fn dismiss_discards_secrets_and_pairing() {
        let mut c = Control::new();
        c.asking = Some(("/wlan".into(), spot("test")));
        c.password = Password("private".into());
        let (tx, rx) = watch::channel(None);
        c.pairing = Some(tx);
        assert!(c.busy_with_input());
        c.collapse();
        assert_eq!(*rx.borrow(), Some(false));
        assert!(c.password.0.is_empty() && c.asking.is_none() && c.page().is_none());
    }

    #[test]
    fn settings_follows_the_panel_without_intercepting_its_keys() {
        let mut c = Control::new();
        c.watch_brightness(true);
        assert!(!c.look.borrow().open);
        assert_eq!(LightWatch::pause(*c.look.borrow()), 1);
        assert_eq!(c.panel_brightness(), None);
        tell(&mut c, News::Light(Some(("panel".into(), 75))));
        assert_eq!(c.panel_brightness(), Some(75));
        let _ = c.update(Msg::Brightness(0));
        assert_eq!(c.panel_brightness(), Some(crate::backlight::MIN_BRIGHTNESS));
        assert_eq!(c.dim(), 0.);
        c.watch_brightness(false);
        assert_eq!(LightWatch::pause(*c.look.borrow()), 30);
    }

    #[test]
    fn remote_light_has_a_floor() {
        let mut c = Control::new();
        assert_eq!(c.dim(), 0.);
        tell(&mut c, News::Light(None));
        let _ = c.update(Msg::Brightness(0));
        assert_eq!(c.dim(), 0.7);
        // The laptop's own screen is dimmed by its lamp.
        tell(&mut c, News::Light(Some(("panel".into(), 60))));
        assert_eq!(c.dim(), 0.);
        let serial = c.slides[1].serial;
        c.slides[1].writing = false;
        let _ = c.update(Msg::Settle(true, serial));
        assert_eq!(c.slides[1].value, 60);
    }

    #[test]
    fn long_names_end_in_dots() {
        let name = "KT_GiGA_2G_Wave2_9D41_Extender_Living";
        let short = elide(name, 14., ui::SANS, 120.);
        assert!(short.ends_with('…') && short.len() < name.len());
        assert!(width(&short, 14., ui::SANS) <= 120.);
        assert_eq!(elide("집", 14., ui::SANS, 120.), "집");
    }

    #[test]
    fn keyboard_walks_through_what_is_shown() {
        let mut c = Control::new();
        for tab in [Tab::Home, Tab::Wifi, Tab::Bluetooth] {
            c.tab = tab;
            drop(c.view());
            assert!(!c.stops.borrow().is_empty());
        }
        c.tab = Tab::Home;
        drop(c.view());
        let first = c.stops.borrow()[0].0.clone();
        let _ = c.update(Msg::Key(Step::Next));
        assert_eq!(c.ring, Some(first.clone()));
        let _ = c.update(Msg::Key(Step::Previous));
        assert_eq!(c.ring, c.stops.borrow().last().map(|s| s.0.clone()));
        let _ = c.update(Msg::Key(Step::Next));
        assert_eq!(c.ring, Some(first));
    }
}
