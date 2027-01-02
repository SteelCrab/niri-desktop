//! Native settings panel. settings.json is the user's sparse set of overrides.
//! The generated KDL is only replaced after niri accepts the candidate file.
mod apps;

use crate::{
    backlight::MIN_BRIGHTNESS,
    browser, network,
    remote::{self, Packing, Size},
    rest::{self, Lid},
    system,
    ui::{self, g},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
pub use apps::App;
use apps::{Choices, KINDS};
use iced::widget::{
    button, column, container, operation, pick_list, row, slider, space, text, text_input, toggler,
    tooltip,
};
use iced::{
    Alignment::Center, Element, Fill, Length::Shrink, Padding, Task, Theme, border,
    keyboard::key::Named,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    env, fmt, fs,
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TABS: [(&str, &str); 7] = [
    (g::MONITOR, "화면"),
    (g::WINDOWS, "창"),
    (g::MOUSE, "마우스"),
    (g::KEYBOARD, "키보드"),
    (g::APPS, "기본 앱"),
    (g::WIFI, "네트워크"),
    (g::LOCK, "잠금과 절전"),
];
const APPS: usize = 4;
const NETWORK: usize = 5;
const REST: usize = 6;
const SCALES: [i32; 7] = [50, 75, 100, 125, 150, 175, 200];
const WIDTHS: [(&str, &str); 4] = [
    ("0.33333", "⅓"),
    ("0.5", "½"),
    ("0.66667", "⅔"),
    ("1.0", "1"),
];
const SCHEMES: [(&str, &str, &str); 3] = [
    ("prefer-light", "라이트", "밝은 테마 사용"),
    ("prefer-dark", "다크", "어두운 테마 사용"),
    (
        "default",
        "시스템 기본값",
        "앱에 밝거나 어두운 테마를 지정하지 않습니다",
    ),
];
const SIDES: [(&str, &str, &str); 4] = [
    ("left", g::BACK, "왼쪽"),
    ("up", "\u{f005d}", "위"),
    ("down", "\u{f0045}", "아래"),
    ("right", "\u{f0054}", "오른쪽"),
];
/// Everything this panel writes. Other keys in settings.json belong to somebody else.
const OWN: [&str; 26] = [
    "battery_percentage",
    "dark_pages",
    "dock_scale",
    "dock_running",
    "gaps",
    "ring",
    "corner",
    "speed",
    "wheel",
    "delay",
    "rate",
    "width",
    "cursor",
    "motion",
    "natural",
    "left",
    "pad_natural",
    "tap",
    "screens",
    "dark",
    "lock",
    "lock_dark",
    "sleep",
    "sleep_ac",
    "lock_sleep",
    "lid",
];
/// After how many minutes something happens by itself.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Span(u32);
const SPANS: [Span; 9] = [
    Span(0),
    Span(1),
    Span(3),
    Span(5),
    Span(10),
    Span(15),
    Span(30),
    Span(60),
    Span(120),
];
impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            0 => f.write_str("안 함"),
            hours if hours % 60 == 0 => write!(f, "{}시간 뒤", hours / 60),
            minutes => write!(f, "{minutes}분 뒤"),
        }
    }
}
const INTERFACE: &str = "org.gnome.desktop.interface";
const HEADER: &str = "// niri-desktop 설정 앱이 관리합니다. 설정을 바꾸면 이 파일을 다시 씁니다.";
const LEGACY_HEADER: &str =
    "// 설정 앱(settings/niri-settings)이 쓴다. 직접 고쳐도 설정 앱에서 바꾸면 덮어쓴다";
const HANDWRITTEN: &str = "직접 작성한 settings.kdl을 보호하기 위해 저장을 취소했습니다";
const LIST: &str = "settings-list";
const TRIAL: &str = "settings-trial";
/// How long a screen change waits for an answer before it is undone.
const KEEP: Duration = Duration::from_secs(12);

#[derive(Debug, Clone)]
pub enum Msg {
    Network(network::Msg),
    Close,
    Guide,
    Wallpaper,
    Tick,
    /// Monitors or the colour mode changed outside this panel.
    Changed,
    Tab(usize),
    Brightness(u8),
    Slider(&'static str, i32),
    Set(&'static str, Value),
    Reset(&'static str),
    AskReset,
    Save,
    Type(String),
    Scheme(&'static str),
    Refresh,
    Scale(String, i32),
    Power(String, bool),
    Mode(String, Mode),
    /// A size for the display seen from another computer.
    Size(String, Size),
    Pack(Packing),
    Place(String, &'static str),
    Confirm(bool),
    /// A drop-down list opened or closed.
    List(bool),
    Default(usize, App),
}

fn range(key: &str) -> (i32, i32, i32, i32) {
    // default, lower bound, upper bound, slider step
    match key {
        "dock_scale" => (100, 70, 160, 5),
        "gaps" => (16, 0, 40, 1),
        "ring" => (4, 0, 8, 1),
        "corner" => (0, 0, 20, 1),
        "speed" => (0, -100, 100, 5),
        "wheel" => (100, 25, 300, 5),
        "delay" => (600, 150, 1000, 10),
        "rate" => (25, 10, 60, 1),
        _ => unreachable!("unknown slider"),
    }
}

fn number(s: &Value, key: &str) -> i32 {
    let (default, min, max, _) = range(key);
    s[key]
        .as_f64()
        .map(|v| (v.round() as i32).clamp(min, max))
        .unwrap_or(default)
}

fn enabled(s: &Value, key: &str) -> bool {
    s[key].as_bool().unwrap_or(matches!(
        key,
        "dock_running" | "motion" | "tap" | "pad_natural" | "lock_dark" | "lock_sleep"
    ))
}

pub fn built_in(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn block(out: &mut String, name: &str, lines: &[String]) {
    if !lines.is_empty() {
        out.push_str(&format!("{name} {{\n    {}\n}}\n", lines.join("\n    ")));
    }
}

fn kdl(s: &Value) -> String {
    let mut out = format!("{HEADER}\n");
    let mut layout = vec![];
    if s["gaps"].is_number() {
        layout.push(format!("gaps {}", number(s, "gaps")));
    }
    if let Some(width) = s["width"]
        .as_str()
        .filter(|w| WIDTHS.iter().any(|(id, _)| id == w))
    {
        layout.push(format!("default-column-width {{ proportion {width}; }}"));
    }
    if s["ring"].is_number() {
        let width = number(s, "ring");
        layout.push(if width == 0 {
            "focus-ring { off; }".into()
        } else {
            format!("focus-ring {{ width {width}; }}")
        });
    }
    block(&mut out, "layout", &layout);
    if !enabled(s, "motion") {
        block(&mut out, "animations", &["off".into()]);
    }
    if s["wheel"].is_number() {
        block(
            &mut out,
            "window-rule",
            &[format!(
                "scroll-factor {:.2}",
                number(s, "wheel") as f64 / 100.
            )],
        );
    }
    let corner = number(s, "corner");
    if corner > 0 {
        block(
            &mut out,
            "window-rule",
            &[
                format!("geometry-corner-radius {corner}"),
                "clip-to-geometry true".into(),
            ],
        );
    }
    if let Some(size @ (24 | 36 | 48)) = s["cursor"].as_i64() {
        block(&mut out, "cursor", &[format!("xcursor-size {size}")]);
    }
    let mut keyboard = vec![];
    for key in ["delay", "rate"] {
        if s[key].is_number() {
            keyboard.push(format!("repeat-{key} {};", number(s, key)));
        }
    }
    let mut mouse = vec![];
    let mut pad = vec![];
    if enabled(s, "natural") {
        mouse.push("natural-scroll;".into());
    }
    if enabled(s, "left") {
        mouse.push("left-handed;".into());
    }
    if enabled(s, "pad_natural") {
        pad.push("natural-scroll;".into());
    }
    if enabled(s, "tap") {
        pad.push("tap;".into());
    }
    if s["speed"].is_number() {
        let speed = format!("accel-speed {:.2};", number(s, "speed") as f64 / 100.);
        pad.push(speed.clone());
        mouse.push(speed);
    }
    // An empty touchpad block explicitly clears the base configuration's flags.
    let mut input = vec![];
    for (name, commands) in [("keyboard", keyboard), ("mouse", mouse), ("touchpad", pad)] {
        if name == "touchpad" || !commands.is_empty() {
            input.push(format!("{name} {{ {} }}", commands.join(" ")));
        }
    }
    block(&mut out, "input", &input);
    if let Some(screens) = s["screens"].as_object() {
        for (name, screen) in screens {
            if !valid_name(name) {
                continue;
            }
            let mut lines = vec![];
            if !built_in(name) && screen["off"] == true {
                lines.push("off".into());
            }
            if let Ok(scale) = serde_json::from_value::<i32>(screen["scale"].clone())
                && SCALES.contains(&scale)
            {
                lines.push(format!("scale {:.2}", scale as f64 / 100.));
            }
            if let Ok([w, h, hz]) = serde_json::from_value::<[u32; 3]>(screen["mode"].clone())
                && w > 0
                && h > 0
                && hz > 0
            {
                lines.push(format!("mode \"{w}x{h}@{:.3}\"", hz as f64 / 1000.));
            }
            if let Ok([x, y]) = serde_json::from_value::<[i32; 2]>(screen["at"].clone()) {
                lines.push(format!("position x={x} y={y}"));
            }
            block(&mut out, &format!("output \"{name}\""), &lines);
        }
    }
    out
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("{program} 실행 실패"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let words = String::from_utf8_lossy(&output.stderr);
    let words = words.trim();
    let skip = words.chars().count().saturating_sub(400);
    Err(anyhow!(words.chars().skip(skip).collect::<String>()))
}

/// The line that says why. niri marks each step with a cross and names the cause last.
fn reason(words: &str) -> &str {
    words
        .lines()
        .rev()
        .find_map(|line| line.split_once('×'))
        .map(|(_, cause)| cause)
        .or_else(|| words.lines().find(|line| !line.trim().is_empty()))
        .unwrap_or_default()
        .trim()
}

/// Cut by width: a Korean letter takes the room of two Latin ones.
fn brief(words: &str, most: usize) -> String {
    let mut room = most;
    let mut short = String::new();
    for c in words.chars() {
        let wide = if c.is_ascii() { 1 } else { 2 };
        if wide > room {
            return short.trim_end().to_owned() + "…";
        }
        room -= wide;
        short.push(c);
    }
    short
}

struct Problem {
    line: String,
    full: String,
    /// It came from the background check and goes away when that works again.
    passing: bool,
}

impl From<anyhow::Error> for Problem {
    fn from(error: anyhow::Error) -> Self {
        let what = error.to_string();
        let mut causes = error.chain().skip(1).map(ToString::to_string);
        let (line, full) = match causes.next() {
            Some(first) => {
                let why = causes.last().unwrap_or(first);
                (
                    format!("{what}: {}", reason(&why)),
                    format!("{what}\n{why}"),
                )
            }
            None => (reason(&what).to_owned(), what),
        };
        Self {
            line: brief(&line, 84),
            full,
            passing: false,
        }
    }
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    ensure!(!path.is_symlink(), "심볼릭 링크를 덮어쓰지 않았습니다");
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_settings(dir: &Path) -> Result<Value> {
    ensure!(dir.is_absolute(), "설정 폴더를 찾지 못했습니다");
    let source = read_optional(&dir.join("settings.json"))?.unwrap_or_else(|| "{}".into());
    let value: Value = serde_json::from_str(&source).context("settings.json을 읽지 못했습니다")?;
    ensure!(
        value.is_object(),
        "settings.json의 형식이 올바르지 않습니다"
    );
    Ok(value)
}

/// Settings that cannot be read are set aside, so that new ones can be saved.
fn open(dir: &Path) -> (Value, Option<Problem>) {
    let error = match read_settings(dir) {
        Ok(value) => return (value, None),
        Err(error) => error,
    };
    let file = dir.join("settings.json");
    let moved = dir.is_absolute() && crate::ipc::set_aside(&file);
    let problem = if moved {
        error.context("저장된 설정을 읽지 못해 처음 값으로 시작합니다")
    } else {
        error
    };
    (json!({}), Some(problem.into()))
}

// Never open an existing temporary file or follow a symlink while writing.
struct Staged(PathBuf);

impl Staged {
    fn new(path: &Path, contents: &str) -> Result<Self> {
        let parent = path.parent().context("저장 경로가 없습니다")?;
        fs::create_dir_all(parent)?;
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("tmp");
        let temp = path.with_extension(format!("{}.new.{extension}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let staged = Self(temp);
        file.write_all(contents.as_bytes())?;
        Ok(staged)
    }

    fn commit(self, target: &Path) -> Result<()> {
        ensure!(!target.is_symlink(), "심볼릭 링크를 덮어쓰지 않았습니다");
        fs::rename(&self.0, target)?;
        // Waiting for a busy disk here would freeze the whole desktop for a second or more.
        if let Ok(file) = fs::File::open(target) {
            thread::spawn(move || file.sync_all());
        }
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn save(dir: &Path, before: &Value, after: &Value) -> Result<()> {
    ensure!(
        read_settings(dir)? == *before,
        "다른 창에서 설정이 바뀌었습니다. 설정을 다시 열어 주세요"
    );
    let target = dir.join("settings.json");
    let pending_json = Staged::new(&target, &(serde_json::to_string_pretty(after)? + "\n"))?;
    let rendered = kdl(after);
    let same = kdl(before) == rendered;
    let path = dir.join("settings.kdl");
    let previous = match read_optional(&path) {
        Ok(previous) => previous,
        Err(_) if same => return pending_json.commit(&target),
        Err(error) => return Err(error),
    };
    let ours = previous.as_deref().is_none_or(|text| {
        matches!(text.lines().next(), Some(HEADER | LEGACY_HEADER)) || text.trim().is_empty()
    });
    // A generated file that no longer says what settings.json says is repaired on the way.
    let current = match &previous {
        Some(text) => *text == rendered,
        None => rendered == kdl(&json!({})),
    };
    if current || (same && !ours) {
        return pending_json.commit(&target);
    }
    ensure!(ours, HANDWRITTEN);
    let pending_kdl = Staged::new(&path, &rendered)?;
    run(
        "niri",
        &[
            "validate",
            "-c",
            pending_kdl.0.to_str().context("설정 경로 오류")?,
        ],
    )?;
    pending_kdl.commit(&path)?;
    if let Err(error) = pending_json.commit(&target) {
        if let Some(old) = previous {
            Staged::new(&path, &old)?.commit(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
        return Err(error);
    }
    Ok(())
}

/// `settings --write`: make settings.kdl say what settings.json says.
pub fn write() -> Result<()> {
    let dir = dirs::config_dir().unwrap_or_default().join("niri");
    let now = read_settings(&dir)?;
    save(&dir, &now, &now)?;
    let found = read_optional(&dir.join("settings.kdl"))?;
    ensure!(found.is_none_or(|text| text == kdl(&now)), HANDWRITTEN);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Mode {
    width: u32,
    height: u32,
    refresh_rate: u32,
}

impl Mode {
    fn argument(&self) -> String {
        format!(
            "{}x{}@{:.3}",
            self.width,
            self.height,
            self.refresh_rate as f64 / 1000.
        )
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} × {}    {:.2} Hz",
            self.width,
            self.height,
            self.refresh_rate as f64 / 1000.
        )
    }
}

#[derive(Debug, PartialEq, Deserialize)]
struct Logical {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
}

impl Logical {
    /// The same pixels at another scale.
    fn rescale(&mut self, scale: f64) {
        for side in [&mut self.width, &mut self.height] {
            *side = (f64::from(*side) * self.scale / scale).round() as i32;
        }
        self.scale = scale;
    }
}

fn beside(side: &str, mine: &Logical, other: &Logical) -> [i32; 2] {
    match side {
        "left" => [other.x.saturating_sub(mine.width), other.y],
        "right" => [other.x.saturating_add(other.width), other.y],
        "up" => [other.x, other.y.saturating_sub(mine.height)],
        _ => [other.x, other.y.saturating_add(other.height)],
    }
}

#[derive(Debug, Deserialize)]
struct Output {
    model: Option<String>,
    logical: Option<Logical>,
    #[serde(default)]
    modes: Vec<Mode>,
    current_mode: Option<usize>,
}

impl Output {
    fn mode(&self) -> Option<&Mode> {
        self.current_mode.and_then(|i| self.modes.get(i))
    }
    fn size(&self) -> Option<(u32, u32)> {
        let logical = self.logical.as_ref()?;
        let full = |v: i32| (v as f64 * logical.scale).round() as u32;
        Some(self.mode().map_or_else(
            || (full(logical.width), full(logical.height)),
            |m| (m.width, m.height),
        ))
    }
}

type Outputs = BTreeMap<String, Output>;

fn outputs() -> Result<Outputs> {
    Ok(serde_json::from_str(&run(
        "niri",
        &["msg", "--json", "outputs"],
    )?)?)
}

pub fn remote_session() -> bool {
    // niri in a window of gnome-kiosk, which is only there for logins from another computer.
    if env::var("XDG_SESSION_DESKTOP").is_ok_and(|name| name == "niri-remote") {
        return true;
    }
    let Some(root) = env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    let Ok(ready) = fs::read_to_string(PathBuf::from(root).join("niri-desktop.ready")) else {
        return false;
    };
    let Ok(display) = env::var("WAYLAND_DISPLAY") else {
        return false;
    };
    Path::new(&display)
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|d| Some(d) == ready.lines().next())
}

fn remote_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("홈 폴더를 찾지 못했습니다")?
        .join(".local/state/niri-settings/remote-scale"))
}

fn remote_scale(name: &str, value: i32, previous: f64) -> Result<()> {
    let path = remote_path()?;
    let file = Staged::new(&path, &format!("{value}\n"))?;
    run(
        "niri",
        &[
            "msg",
            "output",
            name,
            "scale",
            &format!("{:.2}", value as f64 / 100.),
        ],
    )?;
    if let Err(e) = file.commit(&path) {
        let _ = run(
            "niri",
            &["msg", "output", name, "scale", &previous.to_string()],
        );
        return Err(e);
    }
    Ok(())
}

struct Preview {
    name: String,
    revert: Vec<String>,
    changes: Value,
    /// A size only the other computer sees, and when to look whether niri took it.
    size: Option<Size>,
    check_at: Option<Instant>,
    /// Accepted before that look, which has the last word.
    agreed: bool,
    deadline: Instant,
}

impl Preview {
    fn restore(&self) -> Result<()> {
        let mut args = vec!["msg", "output", &self.name];
        args.extend(self.revert.iter().map(String::as_str));
        run("niri", &args)?;
        Ok(())
    }
}

fn scheme() -> String {
    run("gsettings", &["get", INTERFACE, "color-scheme"])
        .unwrap_or_default()
        .trim_matches('\'')
        .to_string()
}

/// What the left arrow, the right arrow and the space bar do on a row.
type Keys = [Option<Msg>; 3];

struct Row<'a> {
    glyph: &'static str,
    name: Cow<'a, str>,
    /// The name of a whole card rather than of one setting.
    lead: bool,
    tip: &'static str,
    control: Element<'a, Msg>,
    /// None for a row that only says something.
    keys: Option<Keys>,
}
impl<'a> Row<'a> {
    fn new(
        glyph: &'static str,
        name: impl Into<Cow<'a, str>>,
        tip: &'static str,
        (control, keys): (Element<'a, Msg>, Keys),
    ) -> Self {
        Self {
            glyph,
            name: name.into(),
            lead: false,
            tip,
            control,
            keys: Some(keys),
        }
    }
    fn view(self, focused: bool) -> Element<'a, Msg> {
        let mut name = text(self.name).size(14.5);
        if self.lead {
            name = name.font(ui::MEDIUM).style(ui::strong);
        }
        let name = row![ui::icon(self.glyph, 18.).style(ui::dim).width(24), name]
            .align_y(Center)
            .spacing(10)
            .width(Fill)
            .height(Fill);
        container(
            row![explain(name, self.tip), self.control]
                .align_y(Center)
                .spacing(10),
        )
        .center_y(ROW)
        .padding([0, 14])
        .style(move |theme: &Theme| container::Style {
            border: border::rounded(ui::CARD)
                .width(if focused { 2 } else { 0 })
                .color(ui::Tone::of(theme).accent),
            ..Default::default()
        })
        .into()
    }
}
const ROW: f32 = 54.;
/// Lists and text fields.
const CONTROL: f32 = 288.;
type Section<'a> = (Option<&'static str>, Vec<Row<'a>>);

/// An explanation that waits, so crossing a page does not set off a row of them.
fn explain<'a>(content: impl Into<Element<'a, Msg>>, words: &'static str) -> Element<'a, Msg> {
    if words.is_empty() {
        return content.into();
    }
    tooltip(
        content,
        container(text(words).size(12.5))
            .max_width(420)
            .padding([4, 9])
            .style(ui::hint),
        tooltip::Position::Bottom,
    )
    .delay(Duration::from_millis(450))
    .into()
}

/// A button that can also show the keyboard's position.
pub fn ringed(
    style: impl Fn(&Theme, button::Status) -> button::Style,
    focused: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let mut style = style(theme, status);
        if focused {
            let t = ui::Tone::of(theme);
            // A ring has to be seen on a filled button too.
            let filled = style.background == Some(t.accent.into());
            let ring = if filled { t.strong } else { t.accent };
            style.border = style.border.width(2).color(ring);
        }
        style
    }
}

/// An icon button with a name for the mouse and a ring for the keyboard.
pub fn tool<'a, M: Clone + 'a>(
    glyph: &'static str,
    name: &'a str,
    message: Option<M>,
    focused: bool,
) -> Element<'a, M> {
    ui::tip(
        button(ui::icon(glyph, 17.).width(18).height(18))
            .padding(7)
            .style(ringed(ui::ghost, focused))
            .on_press_maybe(message),
        name,
        tooltip::Position::Bottom,
    )
}

/// A few exclusive choices; the arrows move between them.
fn choices<'a>(
    options: impl IntoIterator<Item = (Element<'a, Msg>, bool, Msg)>,
) -> (Element<'a, Msg>, Keys) {
    let options: Vec<_> = options.into_iter().collect();
    let keys = beside_current(options.iter().map(|(_, on, msg)| (*on, msg)));
    let options = options
        .into_iter()
        .map(|(label, on, msg)| (label, "", on, msg));
    (ui::segments(options), keys)
}
fn words<'a>(label: impl text::IntoFragment<'a>) -> Element<'a, Msg> {
    text(label).size(13.5).into()
}
fn beside_current<'m>(options: impl Iterator<Item = (bool, &'m Msg)>) -> Keys {
    let options: Vec<_> = options.collect();
    let at = options.iter().position(|(on, _)| *on);
    let get = |i: usize| options.get(i).map(|(_, msg)| (*msg).clone());
    [
        at.and_then(|i| i.checked_sub(1)).and_then(get),
        get(at.map_or(0, |i| i + 1)),
        None,
    ]
}

/// A longer list that opens below its button.
fn list<'a, T: Clone + PartialEq + fmt::Display + 'a>(
    options: &'a [T],
    current: Option<&'a T>,
    hint: &str,
    folds: bool,
    choose: impl Fn(T) -> Msg + 'a,
) -> (Element<'a, Msg>, Keys) {
    let messages: Vec<_> = options.iter().map(|o| choose(o.clone())).collect();
    let keys = beside_current(
        options
            .iter()
            .zip(&messages)
            .map(|(o, msg)| (Some(o) == current, msg)),
    );
    // Eight whole lines, then it scrolls, but never for a single one.
    let line = 13.5 * 1.3 + 14.;
    let menu = if options.len() > 9 {
        (line * 8.).into()
    } else {
        Shrink
    };
    let list = pick_list(options, current, choose)
        .placeholder(hint)
        .width(CONTROL)
        .menu_height(menu)
        .text_size(13.5)
        .padding([7, 11])
        .handle(ui::arrow())
        .style(ui::list)
        .menu_style(ui::menu)
        .on_open(Msg::List(true))
        .on_close(Msg::List(false));
    // iced closes a list only for the pointer. In another place of the tree it starts anew, closed.
    let list = if folds {
        row![list].into()
    } else {
        list.into()
    };
    (list, keys)
}

pub struct Settings {
    pub network: network::Network,
    /// Live backlight level shared with the control centre, outside settings.json.
    pub brightness: Option<u8>,
    dir: PathBuf,
    tab: usize,
    saved: Value,
    draft: Value,
    save_at: Option<Instant>,
    problem: Option<Problem>,
    trial: String,
    appearance: String,
    displays: Outputs,
    remote: bool,
    /// There is a browser that can darken pages.
    browser: bool,
    /// There is an NVIDIA card.
    card: bool,
    store: remote::Store,
    sizes: Vec<Size>,
    preview: Option<Preview>,
    /// "Put everything back?" is on screen.
    resetting: bool,
    /// The row the keyboard is on, and the answer it is on in a question.
    focus: Option<usize>,
    agree: bool,
    /// A drop-down list is open. `folds` closes it, see `list`.
    listing: bool,
    folds: bool,
    refresh_at: Instant,
    /// Attached monitors have to be placed again after the next look at them.
    settle: bool,
    stale: bool,
    looking: Option<JoinHandle<(String, Result<Outputs>)>>,
    apps: Vec<Choices>,
    loading: Option<JoinHandle<Vec<Choices>>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

impl Settings {
    pub fn new() -> Self {
        let dir = dirs::config_dir().unwrap_or_default().join("niri");
        let (saved, problem) = open(&dir);
        let mut panel = Self::with(dir, saved);
        panel.problem = problem;
        panel.appearance = scheme();
        panel.displays = outputs().unwrap_or_default();
        panel.remote = remote_session();
        panel.browser = browser::found();
        panel.card = Path::new("/dev/nvidiactl").exists();
        panel.list_sizes();
        panel
    }

    fn with(dir: PathBuf, saved: Value) -> Self {
        Self {
            network: network::Network::new(),
            brightness: None,
            dir,
            tab: 0,
            draft: saved.clone(),
            saved,
            save_at: None,
            problem: None,
            trial: String::new(),
            appearance: "default".into(),
            displays: Outputs::new(),
            remote: false,
            browser: false,
            card: false,
            store: remote::Store::new(),
            sizes: vec![],
            preview: None,
            resetting: false,
            focus: None,
            agree: false,
            listing: false,
            folds: false,
            refresh_at: Instant::now() + Duration::from_secs(3),
            settle: false,
            stale: false,
            looking: None,
            apps: vec![],
            loading: None,
        }
    }

    /// A screen change still waits for an answer, so this value must outlive its window.
    /// Ends an open list or question. False if there is none and the window may close.
    pub fn escape(&mut self) -> bool {
        if std::mem::take(&mut self.listing) {
            self.folds = !self.folds;
        } else if self.resetting || self.preview.is_some() {
            self.update(Msg::Confirm(false));
        } else {
            return false;
        }
        true
    }

    pub fn asking(&self) -> bool {
        self.preview.is_some()
    }

    pub fn tab(&self) -> usize {
        self.tab
    }

    pub fn brightness_failed(&mut self, reason: &'static str) {
        self.problem = Some(anyhow!(reason).into());
    }

    fn save(&mut self) -> Result<()> {
        self.save_at = None;
        if self.draft != self.saved {
            if let Err(e) = save(&self.dir, &self.saved, &self.draft) {
                self.draft = self.saved.clone();
                return Err(e.context("저장하지 못했습니다"));
            }
            self.saved = self.draft.clone();
        }
        Ok(())
    }

    fn refresh_soon(&mut self) {
        // An answer that is already on its way describes the past.
        self.looking = None;
        self.stale = true;
        self.refresh_at = Instant::now() + Duration::from_millis(300);
    }

    fn change(&mut self, name: &str, changes: Value) -> Result<()> {
        ensure!(valid_name(name), "화면 이름을 확인해 주세요");
        let mut draft = self.draft.clone();
        if draft["screens"].is_null() {
            draft["screens"] = json!({});
        }
        let screens = draft["screens"]
            .as_object_mut()
            .context("화면 설정 형식 오류")?;
        let item = screens.entry(name).or_insert_with(|| json!({}));
        item.as_object_mut()
            .context("화면 설정 형식 오류")?
            .extend(changes.as_object().unwrap().clone());
        self.draft = draft;
        self.save()?;
        self.settle = true;
        self.refresh_soon();
        Ok(())
    }

    fn position(&mut self, name: &str, side: &str) -> Result<()> {
        let logical = |key: &str| self.displays.get(key).and_then(|d| d.logical.as_ref());
        let Some(mine) = logical(name) else {
            return Ok(());
        };
        let Some((other, anchor)) = self
            .displays
            .iter()
            .filter(|(id, _)| *id != name)
            .find_map(|(id, d)| d.logical.as_ref().map(|l| (id, l)))
        else {
            return Ok(());
        };
        let at = beside(side, mine, anchor);
        ensure!(valid_name(name), "화면 이름을 확인해 주세요");
        let mut screens = if self.draft["screens"].is_null() {
            serde_json::Map::new()
        } else {
            self.draft["screens"]
                .as_object()
                .context("화면 설정 형식 오류")?
                .clone()
        };
        for (id, display) in &self.displays {
            if let Some(l) = &display.logical {
                let entry = screens.entry(id).or_insert_with(|| json!({}));
                let item = entry.as_object_mut().context("화면 설정 형식 오류")?;
                item.insert("at".into(), json!([l.x, l.y]));
                item.remove("side");
                item.remove("of");
            }
        }
        self.draft["screens"] = Value::Object(screens);
        self.change(name, json!({"at": at, "side": side, "of": other}))
    }

    /// Put attached monitors back against their neighbours.
    fn realign(&mut self) -> Result<()> {
        let screens = self.draft.get_mut("screens").and_then(Value::as_object_mut);
        for (name, entry) in screens.into_iter().flatten() {
            let (Some(side), Some(other)) = (entry["side"].as_str(), entry["of"].as_str()) else {
                continue;
            };
            let logical = |key: &str| self.displays.get(key).and_then(|d| d.logical.as_ref());
            if let (Some(mine), Some(anchor)) = (logical(name), logical(other)) {
                entry["at"] = json!(beside(side, mine, anchor));
            }
        }
        self.save()
    }

    /// Take in a fresh list of monitors.
    fn see(&mut self, found: Outputs) -> Result<()> {
        let places = |all: &Outputs| all.len();
        let moved = places(&self.displays) != places(&found)
            || found
                .iter()
                .any(|(name, o)| self.displays.get(name).map(|d| &d.logical) != Some(&o.logical));
        self.displays = found;
        self.list_sizes();
        if std::mem::take(&mut self.settle) || moved {
            self.realign()?;
        }
        Ok(())
    }

    fn list_sizes(&mut self) {
        let seen = self.displays.iter().find(|(name, _)| *name != "winit");
        self.sizes = match seen.and_then(|(_, output)| output.size()) {
            Some(now) if self.remote => self.store.sizes(now),
            _ => vec![],
        };
    }

    fn preview(&mut self, name: String, mode: Option<Mode>) -> Result<()> {
        let display = self.displays.get(&name).context("화면을 찾지 못했습니다")?;
        if mode.is_some() && display.mode() == mode.as_ref() {
            return Ok(());
        }
        ensure!(
            display.logical.is_some() && !self.remote && valid_name(&name),
            "이 화면은 변경할 수 없습니다"
        );
        let (revert, changes) = if let Some(mode) = mode {
            ensure!(display.modes.contains(&mode), "사용할 수 없는 해상도입니다");
            let old = display
                .mode()
                .map(Mode::argument)
                .unwrap_or_else(|| "auto".into());
            run("niri", &["msg", "output", &name, "mode", &mode.argument()])?;
            (
                vec!["mode".into(), old],
                json!({"mode": [mode.width, mode.height, mode.refresh_rate]}),
            )
        } else {
            ensure!(
                !built_in(&name) && self.active() > 1,
                "마지막 화면은 끌 수 없습니다"
            );
            run("niri", &["msg", "output", &name, "off"])?;
            (vec!["on".into()], json!({"off": true}))
        };
        self.agree = false;
        self.preview = Some(Preview {
            name,
            revert,
            changes,
            size: None,
            check_at: None,
            agreed: false,
            deadline: Instant::now() + KEEP,
        });
        Ok(())
    }

    /// No panel limits what the other computer sees, but its own window or the graphics
    /// hardware may. So every size but the window's own has to be confirmed.
    fn resize(&mut self, name: String, size: Size) -> Result<()> {
        let now = self.displays.get(&name).and_then(Output::size);
        let (width, height) = now.context("화면을 찾지 못했습니다")?;
        ensure!(
            self.remote && name != "winit" && valid_name(&name) && self.sizes.contains(&size),
            "이 화면은 변경할 수 없습니다"
        );
        self.store.note((width, height))?;
        if !size.is(width, height) {
            run(
                "niri",
                &["msg", "output", &name, "custom-mode", &size.mode()],
            )?;
        }
        self.refresh_soon();
        if size.fits || size.is(width, height) {
            return self.store.keep(size);
        }
        self.agree = false;
        let before = Size {
            width,
            height,
            fits: false,
        };
        let now = Instant::now();
        self.preview = Some(Preview {
            name,
            revert: vec!["custom-mode".into(), before.mode()],
            changes: json!({}),
            size: Some(size),
            check_at: Some(now + Duration::from_millis(1500)),
            agreed: false,
            deadline: now + KEEP,
        });
        Ok(())
    }

    /// niri says yes to every size and then leaves out those the hardware cannot show.
    fn check(&mut self) -> Result<()> {
        let Some(preview) = &mut self.preview else {
            return Ok(());
        };
        if preview.check_at.is_none_or(|at| Instant::now() < at) {
            return Ok(());
        }
        preview.check_at = None;
        let found = outputs()?;
        let now = found.get(&preview.name).and_then(Output::size);
        if let (Some(size), Some((w, h))) = (preview.size, now)
            && !size.is(w, h)
        {
            self.confirm(false)?;
            bail!("이 화면에서 쓸 수 없는 해상도입니다");
        }
        if preview.agreed {
            self.confirm(true)?;
        }
        Ok(())
    }

    fn confirm(&mut self, accept: bool) -> Result<()> {
        if let Some(preview) = &mut self.preview
            && accept
            && let (Some(size), Some(_)) = (preview.size, preview.check_at)
        {
            // niri says yes to every size. Keep this one only once the screen has it.
            let now = outputs()?.get(&preview.name).and_then(Output::size);
            if !now.is_some_and(|(w, h)| size.is(w, h)) {
                preview.agreed = true;
                return Ok(());
            }
        }
        if let Some(preview) = self.preview.take() {
            self.refresh_soon();
            let undo = || preview.restore().context("되돌리지 못했습니다");
            if accept && Instant::now() < preview.deadline {
                let kept = match preview.size {
                    Some(size) => self.store.keep(size),
                    None => self.change(&preview.name, preview.changes.clone()),
                };
                if let Err(e) = kept {
                    undo()?;
                    return Err(e);
                }
            } else {
                undo()?;
            }
        }
        Ok(())
    }

    fn active(&self) -> usize {
        self.displays
            .values()
            .filter(|d| d.logical.is_some())
            .count()
    }

    fn tick(&mut self) -> Result<()> {
        let now = Instant::now();
        if let Some(preview) = &self.preview {
            if now >= preview.deadline {
                self.confirm(false)?;
            }
            return self.check();
        }
        if self.save_at.is_some_and(|at| at <= now) {
            self.save()?;
        }
        if self.loading.as_ref().is_some_and(JoinHandle::is_finished) {
            self.apps = self.loading.take().unwrap().join().unwrap_or_default();
        }
        if self.looking.as_ref().is_some_and(JoinHandle::is_finished)
            && let Ok((scheme, found)) = self.looking.take().unwrap().join()
        {
            self.appearance = scheme;
            match found {
                Ok(found) => {
                    self.problem.take_if(|p| p.passing);
                    self.see(found)?;
                }
                Err(e) => {
                    self.problem = Some(Problem {
                        passing: true,
                        ..e.context("화면 정보를 읽지 못했습니다").into()
                    });
                }
            }
        }
        if (self.tab == 0 || self.settle || self.stale)
            && self.looking.is_none()
            && now >= self.refresh_at
        {
            self.stale = false;
            self.refresh_at = now + Duration::from_secs(3);
            self.looking = Some(thread::spawn(|| (scheme(), outputs())));
        }
        Ok(())
    }

    pub fn update(&mut self, msg: Msg) {
        if !matches!(msg, Msg::Tick | Msg::Changed | Msg::Type(_) | Msg::Save) {
            self.problem = None;
        }
        if let Err(e) = self.apply(msg) {
            self.problem = Some(e.into());
        }
    }

    fn apply(&mut self, msg: Msg) -> Result<()> {
        // A choice closes its list without saying so.
        if !matches!(msg, Msg::Tick | Msg::Changed | Msg::Save) {
            self.listing = matches!(msg, Msg::List(true));
        }
        if self.preview.is_some() && !matches!(msg, Msg::Confirm(_) | Msg::Tick | Msg::Close) {
            return Ok(());
        }
        match msg {
            Msg::Close => {
                self.confirm(false)?;
                self.save()?;
            }
            Msg::Guide | Msg::Wallpaper | Msg::Save => self.save()?,
            Msg::Tick => self.tick()?,
            Msg::Changed => self.refresh_soon(),
            Msg::Tab(tab) if tab < TABS.len() => {
                self.save()?;
                self.tab = tab;
                self.focus = None;
                self.resetting = false;
                self.refresh_at = Instant::now();
                if tab == APPS && self.apps.is_empty() && self.loading.is_none() {
                    self.loading = Some(thread::spawn(apps::choices));
                }
            }
            Msg::Network(_) | Msg::Tab(_) | Msg::Brightness(_) => (),
            Msg::Slider(key, value) => {
                let (_, min, max, _) = range(key);
                self.draft[key] = json!(value.clamp(min, max));
                self.save_at = Some(Instant::now() + Duration::from_millis(150));
            }
            Msg::Set(key, value) => {
                self.draft[key] = value;
                self.save()?;
            }
            // Without an override the value in config.kdl counts again.
            Msg::Reset(key) => {
                if let Some(draft) = self.draft.as_object_mut() {
                    draft.remove(key);
                }
                self.save()?;
            }
            Msg::AskReset => {
                self.resetting = true;
                self.agree = false;
            }
            Msg::Type(value) => self.trial = value,
            Msg::Scheme(name) => {
                run("gsettings", &["set", INTERFACE, "color-scheme", name])
                    .context("색상 모드를 바꾸지 못했습니다")?;
                self.appearance = name.into();
                self.refresh_soon();
            }
            Msg::Refresh => {
                let found = outputs().context("화면 정보를 읽지 못했습니다")?;
                self.appearance = scheme();
                self.see(found)?;
            }
            Msg::Scale(name, scale) => {
                ensure!(
                    SCALES.contains(&scale) && valid_name(&name),
                    "배율을 확인해 주세요"
                );
                if self.remote && name != "winit" {
                    let previous = self
                        .displays
                        .get(&name)
                        .and_then(|d| d.logical.as_ref())
                        .context("화면을 찾지 못했습니다")?
                        .scale;
                    remote_scale(&name, scale, previous).context("배율을 바꾸지 못했습니다")?;
                    self.refresh_soon();
                } else {
                    self.change(&name, json!({"scale": scale}))?;
                }
                // Shown at once; the next answer of niri confirms it.
                if let Some(logical) = self
                    .displays
                    .get_mut(&name)
                    .and_then(|d| d.logical.as_mut())
                {
                    logical.rescale(scale as f64 / 100.);
                }
            }
            Msg::Power(name, true) => {
                run("niri", &["msg", "output", &name, "on"]).context("화면을 켜지 못했습니다")?;
                self.change(&name, json!({"off": false}))?;
            }
            Msg::Power(name, false) => {
                self.preview(name, None).context("화면을 끄지 못했습니다")?
            }
            Msg::Mode(name, mode) => self
                .preview(name, Some(mode))
                .context("화면을 바꾸지 못했습니다")?,
            Msg::Size(name, size) => self
                .resize(name, size)
                .context("해상도를 바꾸지 못했습니다")?,
            Msg::Pack(packing) => self.store.pack(packing)?,
            Msg::Place(name, side) => self.position(&name, side)?,
            Msg::Confirm(yes) if self.resetting => {
                self.resetting = false;
                if yes && let Some(draft) = self.draft.as_object_mut() {
                    draft.retain(|key, _| !OWN.contains(&key.as_str()));
                    self.save()?;
                    self.refresh_soon();
                }
            }
            Msg::Confirm(keep) => self.confirm(keep)?,
            Msg::List(_) => {}
            Msg::Default(index, app) => {
                let choices = self
                    .apps
                    .get_mut(index)
                    .context("앱 종류를 확인해 주세요")?;
                ensure!(choices.apps.contains(&app), "설치된 앱을 선택해 주세요");
                let mut args = vec!["default", app.id.as_str()];
                args.extend_from_slice(KINDS[index].2);
                run("xdg-mime", &args).context("기본 앱을 바꾸지 못했습니다")?;
                choices.selected = Some(app);
            }
        }
        Ok(())
    }

    // ---- keyboard -----------------------------------------------------------
    /// Everything the keyboard can reach on this page, in reading order.
    fn stops(&self) -> Vec<Keys> {
        let press = |msg| [None, None, Some(msg)];
        let mut stops: Vec<_> = self
            .page()
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .filter_map(|row| row.keys)
            .collect();
        if self.tab == NETWORK {
            stops.extend(
                self.network
                    .stops()
                    .into_iter()
                    .map(Msg::Network)
                    .map(press),
            );
        }
        stops.extend(self.tool().map(|(_, _, msg)| press(msg)));
        stops.extend((0..TABS.len()).map(Msg::Tab).map(press));
        stops.extend([Msg::Wallpaper, Msg::Guide].map(press));
        stops
    }

    pub fn key(&mut self, key: Named, shift: bool) -> Task<Msg> {
        if self.preview.is_some() || self.resetting {
            match key {
                Named::ArrowLeft | Named::ArrowRight | Named::Tab => {
                    self.agree = match key {
                        // The first press only shows where the keyboard is: on the safe answer.
                        Named::Tab => !self.agree && self.focus.is_some(),
                        _ => key == Named::ArrowRight,
                    };
                    self.focus = Some(0);
                }
                Named::Enter | Named::Space => return Task::done(Msg::Confirm(self.agree)),
                _ => {}
            }
            return Task::none();
        }
        let stops = self.stops();
        let forward = match key {
            Named::Tab => !shift,
            Named::ArrowDown => true,
            Named::ArrowUp => false,
            Named::PageDown | Named::PageUp => {
                let step = if key == Named::PageDown {
                    1
                } else {
                    TABS.len() - 1
                };
                return Task::done(Msg::Tab((self.tab + step) % TABS.len()));
            }
            Named::ArrowLeft | Named::ArrowRight | Named::Enter | Named::Space => {
                let which = match key {
                    Named::ArrowLeft => 0,
                    Named::ArrowRight => 1,
                    _ => 2,
                };
                return self
                    .focus
                    .and_then(|i| stops.get(i)?[which].clone())
                    .map_or(Task::none(), Task::done);
            }
            _ => return Task::none(),
        };
        let at = match self.focus {
            None => 0,
            Some(i) if forward => (i + 1) % stops.len(),
            Some(i) => (i + stops.len() - 1) % stops.len(),
        };
        self.focus = Some(at);
        // Rows are evenly spread, so this share of the way down always shows the chosen one.
        let inside = stops.len() - TABS.len() - 2;
        let y = if at < inside {
            at as f32 / (inside - 1).max(1) as f32
        } else {
            0.
        };
        let scroll =
            operation::snap_to(LIST, iced::widget::scrollable::RelativeOffset { x: 0., y });
        // Focusing an unknown name takes the caret out of the test field.
        let typing = self.tab == 3 && at == 2;
        let caret = operation::focus(if typing { TRIAL } else { "nothing" });
        Task::batch([scroll, caret])
    }

    // ---- pages --------------------------------------------------------------
    fn slider(&self, glyph: &'static str, key: &'static str, name: &'static str) -> Row<'static> {
        let (default, min, max, step) = range(key);
        let value = number(&self.draft, key);
        let label = match key {
            "dock_scale" | "wheel" => format!("{value}%"),
            "speed" if value > 0 => format!("+{value}"),
            "speed" => value.to_string(),
            "delay" => format!("{:.2}초", value as f32 / 1000.),
            "rate" => format!("{value}회/초"),
            _ => format!("{value} px"),
        };
        let changed = value != default;
        // Its place stays reserved, so that it does not push anything when it appears.
        let undo = container(changed.then(|| {
            ui::tip(
                button(ui::icon(g::UNDO, 15.).width(16).height(16))
                    .padding(5)
                    .style(ui::ghost)
                    .on_press(Msg::Reset(key)),
                "처음 값으로",
                tooltip::Position::Top,
            )
        }))
        .width(26);
        let control = row![
            undo,
            slider(min..=max, value, move |value| Msg::Slider(key, value))
                .step(step)
                .on_release(Msg::Save)
                .style(ui::rail)
                .width(196),
            text(label)
                .size(13)
                .style(ui::dim)
                .width(56)
                .align_x(iced::Right),
        ]
        .spacing(8)
        .align_y(Center);
        let near = |by: i32| Some(Msg::Slider(key, (value + by).clamp(min, max)));
        let keys = [near(-step), near(step), changed.then_some(Msg::Reset(key))];
        let tip = match key {
            "dock_scale" => "화면 아래 검색창과 고정된 앱 아이콘의 크기",
            "ring" => "활성 창을 둘러싼 테두리 두께",
            "corner" => "값이 클수록 창 모서리가 둥글어집니다",
            "speed" => "컴퓨터에 직접 연결한 마우스의 이동 속도",
            "delay" => "키를 누른 뒤 반복 입력이 시작되기까지의 시간",
            _ => "",
        };
        Row::new(glyph, name, tip, (control.into(), keys))
    }

    fn toggle(
        &self,
        glyph: &'static str,
        key: &'static str,
        name: &'static str,
        tip: &'static str,
    ) -> Row<'static> {
        let on = enabled(&self.draft, key);
        let (control, keys) = switch(on, move |v| Msg::Set(key, json!(v)));
        // The pointer rests on the switch after the click.
        Row::new(glyph, name, tip, (explain(control, tip), keys))
    }

    fn windows(&self) -> Vec<Section<'_>> {
        let width = self.draft["width"].as_str().unwrap_or("0.5");
        let widths = WIDTHS.map(|(id, label)| {
            let label = if id == "1.0" {
                explain(container(words(label)).center_x(22), "화면 가득")
            } else {
                // Fractions are drawn small.
                text(label).size(17).line_height(1.).into()
            };
            (label, width == id, Msg::Set("width", json!(id)))
        });
        vec![
            (
                None,
                vec![
                    self.slider("\u{f10a9}", "dock_scale", "독 크기"),
                    self.toggle(
                        "\u{f0614}",
                        "dock_running",
                        "실행 중인 앱도 표시",
                        "고정하지 않은 앱도 켜져 있는 동안 독에 나타납니다",
                    ),
                ],
            ),
            (
                None,
                vec![
                    self.slider("\u{f11d9}", "gaps", "창 사이 간격"),
                    self.slider("\u{f0763}", "ring", "테두리 두께"),
                    self.slider("\u{f0607}", "corner", "모서리 반경"),
                    Row::new(
                        "\u{f084e}",
                        "새 창 너비",
                        "화면 너비에서 새 창이 차지하는 몫",
                        choices(widths),
                    ),
                    self.toggle(
                        "\u{f05d8}",
                        "motion",
                        "애니메이션",
                        "끄면 창 전환 효과를 생략합니다",
                    ),
                ],
            ),
        ]
    }

    fn pointer(&self) -> Vec<Section<'_>> {
        let cursor = self.draft["cursor"].as_u64().unwrap_or(24);
        let sizes = [(24, "1×"), (36, "1.5×"), (48, "2×")]
            .map(|(id, label)| (words(label), cursor == id, Msg::Set("cursor", json!(id))));
        vec![
            (
                None,
                vec![
                    Row::new("\u{f01c0}", "커서 크기", "", choices(sizes)),
                    self.slider("\u{f0e79}", "wheel", "스크롤 속도"),
                    self.slider("\u{f04c5}", "speed", "포인터 속도"),
                ],
            ),
            (
                Some("마우스"),
                vec![
                    self.toggle(
                        "\u{f04e2}",
                        "natural",
                        "자연 스크롤",
                        "컴퓨터에 직접 연결한 마우스의 휠 방향을 반대로 바꿉니다",
                    ),
                    self.toggle(
                        "\u{f10e7}",
                        "left",
                        "왼손잡이 모드",
                        "컴퓨터에 직접 연결한 마우스의 왼쪽과 오른쪽 버튼을 바꿉니다",
                    ),
                ],
            ),
            (
                Some("터치패드"),
                vec![
                    self.toggle(
                        "\u{f07f8}",
                        "pad_natural",
                        "자연 스크롤",
                        "손가락을 움직이는 방향으로 내용이 움직입니다",
                    ),
                    self.toggle(
                        "\u{f0741}",
                        "tap",
                        "탭하여 클릭",
                        "터치패드를 가볍게 두드려 클릭합니다",
                    ),
                ],
            ),
        ]
    }

    fn keyboard(&self) -> Vec<Section<'_>> {
        let trial = text_input("키를 길게 눌러 보세요", &self.trial)
            .id(TRIAL)
            .size(14)
            .width(CONTROL)
            .padding([7, 11])
            .style(ui::field)
            .on_input(Msg::Type);
        vec![(
            None,
            vec![
                self.slider("\u{f051b}", "delay", "반복 대기 시간"),
                self.slider("\u{f0211}", "rate", "키 반복 속도"),
                Row::new(
                    "\u{f0cb6}",
                    "입력 테스트",
                    "",
                    (trial.into(), Keys::default()),
                ),
            ],
        )]
    }

    fn defaults(&self) -> Vec<Section<'_>> {
        let rows = self
            .apps
            .iter()
            .enumerate()
            .filter(|(_, options)| !options.apps.is_empty())
            .map(|(i, options)| {
                let (glyph, name, _) = KINDS[i];
                let control = list(
                    &options.apps,
                    options.selected.as_ref(),
                    "앱 선택",
                    self.folds,
                    move |app| Msg::Default(i, app),
                );
                Row::new(glyph, name, "", control)
            });
        vec![(None, rows.collect())]
    }

    fn span(
        &self,
        glyph: &'static str,
        key: &'static str,
        name: &'static str,
        tip: &'static str,
    ) -> Row<'_> {
        let minutes = self.draft[key].as_u64().unwrap_or(0) as u32;
        let current = SPANS.iter().find(|span| span.0 == minutes);
        // The file may hold a time that is not in the list.
        let hint = Span(minutes).to_string();
        let control = list(&SPANS, current, &hint, self.folds, move |span| {
            if span.0 == 0 {
                Msg::Reset(key)
            } else {
                Msg::Set(key, json!(span.0))
            }
        });
        Row::new(glyph, name, tip, control)
    }

    fn resting(&self) -> Vec<Section<'_>> {
        let battery = system::battery().is_some();
        let locking = vec![
            self.span(
                "\u{f0341}",
                "lock",
                "자동 잠금",
                "아무것도 만지지 않으면 화면을 잠급니다",
            ),
            self.toggle(
                g::SLEEP,
                "lock_sleep",
                "절전 전에 잠금",
                "깨어났을 때 암호를 묻습니다",
            ),
        ];
        let mut screen = vec![
            self.span(
                "\u{f0d90}",
                "dark",
                "화면 끄기",
                "만지면 바로 다시 켜집니다",
            ),
            self.toggle(
                g::LOCK,
                "lock_dark",
                "잠근 뒤 화면 끄기",
                "잠그고 1분이 지나면 화면을 끕니다",
            ),
        ];
        let mut sleeping = vec![];
        if battery {
            screen.push(self.toggle(
                "\u{f0079}",
                "battery_percentage",
                "배터리 잔량을 백분율로 표시",
                "상단 바의 배터리 아이콘 옆에 표시합니다",
            ));
            sleeping.push(self.span("\u{f0079}", "sleep", "배터리 사용 중", ""));
        }
        let plugged = if battery {
            "전원 연결 중"
        } else {
            "자동 절전"
        };
        sleeping.push(self.span("\u{f06a5}", "sleep_ac", plugged, ""));
        if let Some(system) = rest::lid_policy() {
            let chosen = rest::Plan::read(&self.draft).lid.unwrap_or(system);
            let lids = [
                (Lid::Nothing, "nothing", "그대로"),
                (Lid::Lock, "lock", "잠금"),
                (Lid::Sleep, "sleep", "절전"),
            ]
            .map(|(lid, id, name)| {
                // What the system does anyway needs no override.
                let msg = if lid == system {
                    Msg::Reset("lid")
                } else {
                    Msg::Set("lid", json!(id))
                };
                (words(name), lid == chosen, msg)
            });
            sleeping.push(Row::new(
                "\u{f0322}",
                "뚜껑을 닫으면",
                "다른 모니터가 연결되어 있으면 그대로 둡니다",
                choices(lids),
            ));
        }
        vec![
            (None, locking),
            (None, screen),
            (Some(if battery { "자동 절전" } else { "절전" }), sleeping),
        ]
    }

    fn brightness_row(value: u8) -> Row<'static> {
        let value = value.clamp(MIN_BRIGHTNESS, 100);
        let control = row![
            slider(MIN_BRIGHTNESS..=100, value, Msg::Brightness).style(ui::rail),
            text(format!("{value}%"))
                .size(13)
                .style(ui::dim)
                .width(56)
                .align_x(iced::Right),
        ]
        .width(CONTROL)
        .spacing(8)
        .align_y(Center);
        let keys = [
            Some(Msg::Brightness(value.saturating_sub(5).max(MIN_BRIGHTNESS))),
            Some(Msg::Brightness((value + 5).min(100))),
            None,
        ];
        Row::new(
            g::SUN,
            "화면 밝기",
            "좌우 방향키로 5%씩 조절할 수 있습니다",
            (control.into(), keys),
        )
    }

    fn screen<'a>(&'a self, name: &'a String, output: &'a Output) -> Section<'a> {
        let remote = self.remote && name != "winit";
        let (glyph, label) = if remote {
            ("\u{f08b9}", "맥에서 보는 화면")
        } else if name == "winit" {
            (g::MONITOR, "창 안의 화면")
        } else if built_in(name) {
            ("\u{f0322}", "노트북 화면")
        } else {
            let model = output.model.as_deref().filter(|model| *model != "Unknown");
            (g::MONITOR, model.unwrap_or(name))
        };
        let size = output
            .size()
            .map(|(w, h)| text(format!("{w} × {h}")).size(13).style(ui::dim));
        let removable = !remote
            && !built_in(name)
            && self.displays.len() > 1
            && (output.logical.is_none() || self.active() > 1);
        let power =
            removable.then(|| switch(output.logical.is_some(), |on| Msg::Power(name.clone(), on)));
        let (power, keys) = match power {
            Some((control, keys)) => (Some(explain(control, "켜기/끄기")), Some(keys)),
            None => (None, None),
        };
        let mut rows = vec![Row {
            lead: true,
            keys,
            ..Row::new(
                glyph,
                label,
                "",
                (
                    row![size, power].spacing(12).align_y(Center).into(),
                    Keys::default(),
                ),
            )
        }];
        let Some(logical) = &output.logical else {
            return (None, rows);
        };
        if !remote
            && built_in(name)
            && let Some(value) = self.brightness
        {
            rows.push(Self::brightness_row(value));
        }
        let selected = SCALES
            .into_iter()
            .min_by_key(|v| (*v - (logical.scale * 100.).round() as i32).abs());
        let scales = SCALES.map(|value| {
            (
                words(format!("{value}%")),
                selected == Some(value),
                Msg::Scale(name.clone(), value),
            )
        });
        rows.push(Row::new(
            "\u{f06ed}",
            "배율",
            if remote {
                "작을수록 넓게, 클수록 크게 보입니다\n맥에서 접속할 때마다 이 배율로 열립니다"
            } else {
                "작을수록 넓게, 클수록 크게 보입니다"
            },
            choices(scales),
        ));
        if remote {
            let now = output.size();
            let current = self
                .sizes
                .iter()
                .find(|s| now.is_some_and(|(w, h)| s.is(w, h)));
            rows.push(Row::new(
                "\u{f0a24}",
                "해상도",
                "맥에서 접속할 때마다 이 크기로 열립니다",
                list(
                    &self.sizes,
                    current,
                    "해상도 선택",
                    self.folds,
                    |size| Msg::Size(name.clone(), size),
                ),
            ));
            if self.card {
                rows.push(self.packing());
            }
            return (None, rows);
        }
        if !output.modes.is_empty() && name != "winit" {
            rows.push(Row::new(
                "\u{f0a24}",
                "해상도",
                "",
                list(&output.modes, output.mode(), "자동", self.folds, |mode| {
                    Msg::Mode(name.clone(), mode)
                }),
            ));
        }
        let other = self
            .displays
            .iter()
            .filter(|(id, _)| *id != name)
            .find_map(|(_, d)| d.logical.as_ref());
        if let Some(other) = other {
            let places = SIDES.map(|(side, glyph, tip)| {
                (
                    ui::tip(
                        ui::icon(glyph, 16.).width(24).height(20),
                        tip,
                        tooltip::Position::Top,
                    ),
                    beside(side, logical, other) == [logical.x, logical.y],
                    Msg::Place(name.clone(), side),
                )
            });
            rows.push(Row::new(
                "\u{f037a}",
                "화면 배치",
                "다른 화면의 어느 쪽에 있나요?",
                choices(places),
            ));
        }
        (None, rows)
    }

    /// Only where niri-rdp can use an NVIDIA card.
    fn packing(&self) -> Row<'_> {
        let chosen = self.store.packing();
        let ways = [
            (
                Packing::Card,
                "그래픽카드",
                "가볍고 부드럽습니다. 작은 빨간 글자와 파란 글자의 색이 조금 옅어집니다",
            ),
            (
                Packing::Sharp,
                "색까지 선명하게",
                "그래픽카드를 쓰면서 색도 그대로 보냅니다. 맥에서 안 되면 저절로 돌아옵니다",
            ),
            (
                Packing::Processor,
                "프로세서",
                "색은 그대로지만 프로세서와 네트워크를 많이 씁니다",
            ),
        ]
        .map(|(way, name, tip)| (explain(words(name), tip), way == chosen, Msg::Pack(way)));
        let refused = self.store.refused(chosen);
        Row::new(
            if refused { "\u{f05d6}" } else { "\u{f08ae}" },
            "화면 전송",
            if refused {
                "맥에서 열리지 않아 다른 방식으로 보내고 있습니다\n다시 누르면 다음 접속 때 한 번 더 해 봅니다"
            } else {
                "다음에 접속할 때부터 바뀝니다"
            },
            choices(ways),
        )
    }

    fn screens(&self) -> Vec<Section<'_>> {
        let mut page: Vec<_> = self
            .displays
            .iter()
            .map(|(name, output)| self.screen(name, output))
            .collect();
        if page.is_empty() {
            let again = tool(g::REFRESH, "다시 찾기", Some(Msg::Refresh), false);
            page.push((
                None,
                vec![Row::new(
                    g::MONITOR,
                    "연결된 화면이 없습니다",
                    "",
                    (again, [None, None, Some(Msg::Refresh)]),
                )],
            ));
        }
        let modes = SCHEMES.map(|(id, name, tip)| {
            let glyph = match id {
                "prefer-light" => Some(g::SUN),
                "prefer-dark" => Some(g::MOON),
                _ => None,
            };
            let label = row![glyph.map(|glyph| ui::icon(glyph, 15.)), words(name)]
                .spacing(6)
                .align_y(Center);
            (explain(label, tip), self.appearance == id, Msg::Scheme(id))
        });
        let mut colours = vec![Row::new(
            "\u{f050e}",
            "색상 모드",
            "앱에서 시스템 설정을 선택하면 이 모드를 따릅니다",
            choices(modes),
        )];
        if self.browser {
            colours.push(self.toggle(
                "\u{f059f}",
                "dark_pages",
                "웹페이지도 어둡게",
                "다크 모드에서 밝은 사이트를 어둡게 바꿉니다. 크롬을 껐다 켜면 적용됩니다",
            ));
        }
        page.push((None, colours));
        page
    }

    fn page(&self) -> Vec<Section<'_>> {
        match self.tab {
            0 => self.screens(),
            1 => self.windows(),
            2 => self.pointer(),
            3 => self.keyboard(),
            APPS => self.defaults(),
            REST => self.resting(),
            _ => vec![],
        }
    }

    /// The page's own button, beside the close button.
    fn tool(&self) -> Option<(&'static str, &'static str, Msg)> {
        let changed = || OWN.iter().any(|key| self.draft.get(key).is_some());
        match self.tab {
            NETWORK => Some((g::REFRESH, "새로 고침", Msg::Network(network::Msg::Refresh))),
            APPS => None,
            _ => changed().then_some((g::UNDO, "설정을 모두 처음 값으로", Msg::AskReset)),
        }
    }

    // ---- view ---------------------------------------------------------------
    fn question(&self) -> Option<Element<'_, Msg>> {
        let (glyph, title, detail, no, yes, left) = if let Some(preview) = &self.preview {
            let left = preview.deadline.saturating_duration_since(Instant::now());
            (
                g::MONITOR,
                if preview.changes["off"] == true {
                    "화면을 꺼 둘까요?"
                } else {
                    "이 해상도를 그대로 둘까요?"
                },
                format!("{:.0}초 뒤 원래대로 돌아갑니다", left.as_secs_f32().ceil()),
                "되돌리기",
                "이대로 두기",
                Some(left.as_secs_f32() / KEEP.as_secs_f32()),
            )
        } else if self.resetting {
            (
                g::UNDO,
                "설정을 모두 처음 값으로 되돌릴까요?",
                "화면, 창, 마우스, 키보드, 잠금과 절전에서 바꾼 값이 지워집니다".into(),
                "취소",
                "되돌리기",
                None,
            )
        } else {
            return None;
        };
        let keyed = self.focus.is_some();
        let answer = |label, yes: bool| {
            button(text(label).size(14).center())
                .padding([9, 20])
                .on_press(Msg::Confirm(yes))
                .style(ringed(
                    if yes { ui::solid } else { ui::soft },
                    keyed && self.agree == yes,
                ))
        };
        let body = column![
            ui::icon(glyph, 34.).style(ui::dim),
            column![ui::title(title), text(detail).size(13.5).style(ui::dim)]
                .spacing(5)
                .align_x(Center),
            left.map(|part| container(ui::bar(part)).width(220)),
            row![answer(no, false), answer(yes, true)].spacing(10)
        ]
        .spacing(20)
        .align_x(Center);
        Some(container(body).center(Fill).into())
    }

    fn body(&self, rows: usize) -> Element<'_, Msg> {
        if let Some(question) = self.question() {
            return question;
        }
        let title = if self.tab == 2 {
            "마우스와 터치패드"
        } else {
            TABS[self.tab].1
        };
        let tool_ = self.tool().map(|(glyph, name, msg)| {
            let usable = self.tab != NETWORK || !self.network.busy();
            tool(glyph, name, usable.then_some(msg), self.focus == Some(rows))
        });
        let header = row![
            ui::title(title).width(Fill),
            tool_,
            ui::tip(
                ui::close(Msg::Close),
                "닫기 (Esc)",
                tooltip::Position::Bottom
            )
        ]
        .spacing(2)
        .align_y(Center);

        let mut page = column![].spacing(14).width(Fill);
        if self.tab == NETWORK {
            page = page.push(self.network.view(self.focus).map(Msg::Network));
        } else if self.tab == APPS && self.apps.is_empty() {
            page = page.push(quiet(if self.loading.is_some() {
                "설치된 앱을 확인하는 중…"
            } else {
                "설치된 앱이 없습니다"
            }));
        }
        if self.tab == REST && self.remote {
            page = page.push(quiet("원격으로 쓰는 동안에는 자동 잠금만 동작합니다"));
        }
        let mut stop = 0;
        for (name, rows) in self.page() {
            let rows = rows.into_iter().map(|row| {
                let focused = row.keys.is_some() && {
                    stop += 1;
                    self.focus == Some(stop - 1)
                };
                row.view(focused)
            });
            let group = ui::group(rows.collect());
            page = page.push(match name {
                Some(name) => column![container(ui::heading(name)).padding([0, 4]), group]
                    .spacing(7)
                    .into(),
                None => group,
            });
        }
        let problem = self.problem.as_ref().map(|problem| {
            tooltip(
                row![
                    ui::icon("\u{f05d6}", 15.).style(ui::bad),
                    text(&problem.line)
                        .size(12.5)
                        .wrapping(text::Wrapping::None)
                        .style(ui::bad)
                ]
                .spacing(7)
                .align_y(Center),
                container(ui::prose(&problem.full).size(12.5))
                    .max_width(500)
                    .padding([5, 10])
                    .style(ui::hint),
                tooltip::Position::Top,
            )
        });
        column![header, ui::scrolling(page).id(LIST).height(Fill), problem]
            .spacing(13)
            .padding(Padding::from([15, 18]).left(20))
            .into()
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let asking = self.preview.is_some();
        // The keyboard comes here after the page itself.
        let rows = self.stops().len() - TABS.len() - 2;
        let first = rows - usize::from(self.tool().is_some());
        let item = |glyph, name, current: bool, msg: Msg, stop: usize| {
            button(
                row![
                    ui::icon(glyph, 18.).width(20),
                    text(name).size(14.5).line_height(1.3)
                ]
                .spacing(11)
                .align_y(Center),
            )
            .width(Fill)
            .padding([9, 11])
            .style(ringed(
                ui::pick(current),
                !asking && self.focus == Some(rows + stop),
            ))
            .on_press_maybe((!asking).then_some(msg))
        };
        let mut side = column![].spacing(3);
        for (i, (glyph, name)) in TABS.into_iter().enumerate() {
            side = side.push(item(glyph, name, i == self.tab, Msg::Tab(i), i));
        }
        side = side
            .push(space().height(Fill))
            .push(explain(
                item(g::PALETTE, "꾸미기", false, Msg::Wallpaper, TABS.len()),
                "배경화면과 테마",
            ))
            .push(explain(
                item("\u{f0633}", "단축키", false, Msg::Guide, TABS.len() + 1),
                "마우스를 올려 단축키 동작 미리보기",
            ));
        let side = container(side)
            .width(168)
            .height(Fill)
            .padding(10)
            .style(|theme: &Theme| container::Style {
                border: border::rounded(border::left(ui::PANEL - 1.)),
                ..ui::well(theme)
            });
        // The frame's own border stays visible around both halves.
        container(row![side, self.body(first)]).padding(1).into()
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        let _ = self.confirm(false);
        let _ = self.save();
    }
}

fn switch<'a>(on: bool, set: impl Fn(bool) -> Msg + 'a) -> (Element<'a, Msg>, Keys) {
    let keys = [None, None, Some(set(!on))];
    let control = toggler(on).size(22).style(ui::switch).on_toggle(set);
    (control.into(), keys)
}

/// One dim line for a page that has nothing to show yet.
pub fn quiet<'a, M: 'a>(words: &'a str) -> Element<'a, M> {
    container(ui::prose(words).size(13.5).style(ui::dim))
        .padding([10, 4])
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Tests never open the running compositor's socket or modify user settings.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = env::temp_dir().join(format!(
                "niri-settings-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn panel(&self, saved: Value) -> Settings {
            let mut panel = Settings::with(self.0.clone(), saved);
            panel.refresh_at = Instant::now() + Duration::from_secs(60);
            panel
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn dock_is_live_clamped_and_preserves_unrelated_values() {
        let fixture = Fixture::new();
        let original = json!({"tap": false, "extra": {"color":"blue"}, "gaps":5});
        fs::write(fixture.0.join("settings.json"), original.to_string()).unwrap();
        fs::write(fixture.0.join("settings.kdl"), "// my file").unwrap();
        let mut panel = fixture.panel(original.clone());
        for (requested, expected) in [(65, 70), (115, 115), (170, 160)] {
            panel.update(Msg::Slider("dock_scale", requested));
            panel.update(Msg::Save);
            assert!(panel.problem.is_none());
            let mut wanted = original.clone();
            wanted["dock_scale"] = json!(expected);
            assert_eq!(read_settings(&fixture.0).unwrap(), wanted);
            assert_eq!(
                fs::read_to_string(fixture.0.join("settings.kdl")).unwrap(),
                "// my file"
            );
        }
    }

    #[test]
    fn never_overwrites_handwritten_malformed_or_concurrently_changed_files() {
        let fixture = Fixture::new();
        let json_path = fixture.0.join("settings.json");
        let kdl_path = fixture.0.join("settings.kdl");
        fs::write(&kdl_path, "// custom").unwrap();
        let initial = json!({});
        assert!(save(&fixture.0, &initial, &json!({"gaps": 6})).is_err());
        assert!(!json_path.exists());
        for raw in ["[", "null", "[]", r#"{"other":true}"#] {
            fs::write(&json_path, raw).unwrap();
            assert!(save(&fixture.0, &initial, &json!({"dock_scale":110})).is_err());
            assert_eq!(fs::read_to_string(&json_path).unwrap(), raw);
        }
        assert_eq!(fs::read_to_string(kdl_path).unwrap(), "// custom");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn only_known_settings_become_niri_directives() {
        let value = json!({
            "gaps":1000,"speed":-105,"delay":5,"rate":1000,"tap":false,"pad_natural":false,
            "motion":false,"ring":0,"natural":true,"left":true,"cursor":48,"wheel":125,
            "width":"0.5; off;","screens":{"eDP-1":{"off":true},"HDMI-A-1":{"off":true},
            "DP-1\"\nspawn-at-startup":{"scale":125},"bad":{"mode":["hello",20,30]}}
        });
        let text = kdl(&value);
        for word in [
            "gaps 40",
            "left-handed;",
            "repeat-delay 150;",
            "repeat-rate 60;",
            "accel-speed -1.00;",
            "focus-ring { off; }",
            "animations {",
            "scroll-factor 1.25",
            "xcursor-size 48",
            "output \"HDMI-A-1\"",
        ] {
            assert!(text.contains(word), "{word} missing from {text}");
        }
        for word in [
            "default-column-width",
            "spawn-at-startup",
            "eDP-1",
            "hello",
            "tap;",
        ] {
            assert!(!text.contains(word));
        }
        assert_eq!(text.matches("natural-scroll;").count(), 1);
        assert!(kdl(&json!({"tap":false,"pad_natural":false})).contains("touchpad {  }"));
    }

    #[test]
    fn generated_config_validates_with_niri_if_installed() {
        if Command::new("niri").arg("--version").output().is_err() {
            return;
        }
        let fixture = Fixture::new();
        fs::write(fixture.0.join("settings.kdl"), format!("{LEGACY_HEADER}\n")).unwrap();
        let mut previous = json!({});
        for (width, _) in WIDTHS {
            let s = json!({
                "gaps":0, "ring":0, "motion": false, "width":width, "corner":20,
                "tap":false,"pad_natural":false,"delay":150,"rate":60,"wheel":300,"cursor":36,
                "screens":{"eDP-1":{"scale":125,"mode":[1920,1080,60015],"at":[-960,0]},
                           "DP-1":{"off":true}},
            });
            save(&fixture.0, &previous, &s).unwrap();
            assert_eq!(read_settings(&fixture.0).unwrap(), s);
            assert_eq!(
                fs::read_to_string(fixture.0.join("settings.kdl")).unwrap(),
                kdl(&s)
            );
            previous = s;
        }
        save(
            &fixture.0,
            &previous,
            &json!({"speed":-100,"natural":true,"left":true}),
        )
        .unwrap();
    }

    #[test]
    fn logical_screen_geometry_and_exact_refresh_rates() {
        let outputs: Outputs = serde_json::from_value(json!({
            "DP-1":{"model":"Screen","current_mode":0,"modes":[{"width":1920,"height":1080,"refresh_rate":59940}],
                    "logical":{"x":200,"y":100,"width":1280,"height":720,"scale":1.5}},
            "eDP-1":{"logical":{"x":0,"y":0,"width":960,"height":540,"scale":2.0}},
        })).unwrap();
        let mine = outputs["eDP-1"].logical.as_ref().unwrap();
        let other = outputs["DP-1"].logical.as_ref().unwrap();
        assert_eq!(beside("left", mine, other), [-760, 100]);
        assert_eq!(beside("up", mine, other), [200, -440]);
        assert_eq!(beside("right", mine, other), [1480, 100]);
        assert_eq!(beside("down", mine, other), [200, 820]);
        assert_eq!(
            outputs["DP-1"].mode().unwrap().argument(),
            "1920x1080@59.940"
        );
    }

    #[test]
    fn all_native_tabs_build_without_a_wayland_session() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel(json!({}));
        panel.displays = serde_json::from_value(json!({
            "eDP-1":{"logical":{"x":0,"y":0,"width":960,"height":540,"scale":2.0}},
        }))
        .unwrap();
        panel.apps = KINDS.iter().map(|_| Choices::default()).collect();
        for tab in 0..TABS.len() {
            panel.update(Msg::Tab(tab));
            let _ = panel.view();
        }
        panel.update(Msg::Type("키보드 입력".into()));
        assert_eq!(panel.trial, "키보드 입력");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
    }

    fn has_niri() -> bool {
        Command::new("niri").arg("--version").output().is_ok()
    }

    #[test]
    fn unreadable_settings_are_set_aside_and_never_lost() {
        let fixture = Fixture::new();
        let file = fixture.0.join("settings.json");
        for (raw, kept) in [("[", "settings.json.bad"), ("[1]", "settings.json.bad2")] {
            fs::write(&file, raw).unwrap();
            let (value, problem) = open(&fixture.0);
            assert_eq!(value, json!({}));
            assert!(problem.unwrap().line.starts_with("저장된 설정을 읽지 못해"));
            assert!(!file.exists());
            assert_eq!(fs::read_to_string(fixture.0.join(kept)).unwrap(), raw);
        }
        assert_eq!(
            fs::read_to_string(fixture.0.join("settings.json.bad")).unwrap(),
            "["
        );
        // A link belongs to somebody's dotfiles and stays where it is.
        std::os::unix::fs::symlink("settings.json.bad", &file).unwrap();
        assert!(open(&fixture.0).1.is_some());
        assert!(file.is_symlink());
    }

    #[test]
    fn a_stale_generated_file_is_repaired_by_any_change() {
        if !has_niri() {
            return;
        }
        let fixture = Fixture::new();
        let (json, kdl_file) = (
            fixture.0.join("settings.json"),
            fixture.0.join("settings.kdl"),
        );
        // settings.json was deleted, its directives stayed behind.
        fs::write(&kdl_file, kdl(&json!({"gaps": 30}))).unwrap();
        save(&fixture.0, &json!({}), &json!({"dock_scale": 120})).unwrap();
        assert_eq!(fs::read_to_string(&kdl_file).unwrap(), kdl(&json!({})));
        fs::remove_file(&kdl_file).unwrap();
        fs::write(&json, r#"{"gaps": 5}"#).unwrap();
        let now = read_settings(&fixture.0).unwrap();
        save(&fixture.0, &now, &now).unwrap();
        assert!(fs::read_to_string(&kdl_file).unwrap().contains("gaps 5"));
    }

    #[test]
    fn resets_forget_the_override_and_leave_foreign_keys() {
        if !has_niri() {
            return;
        }
        let fixture = Fixture::new();
        let saved = json!({"gaps": 5, "ring": 2, "tap": false, "other": 1});
        fs::write(fixture.0.join("settings.json"), saved.to_string()).unwrap();
        let mut panel = fixture.panel(saved);
        panel.update(Msg::Reset("gaps"));
        assert_eq!(
            read_settings(&fixture.0).unwrap(),
            json!({"ring": 2, "tap": false, "other": 1})
        );
        for (answer, left) in [
            (false, json!({"ring": 2, "tap": false, "other": 1})),
            (true, json!({"other": 1})),
        ] {
            panel.update(Msg::AskReset);
            panel.update(Msg::Confirm(answer));
            assert!(panel.problem.is_none());
            assert_eq!(read_settings(&fixture.0).unwrap(), left);
        }
        assert!(panel.tool().is_none());
    }

    #[test]
    fn times_and_the_lid_are_saved_and_read_back() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel(json!({"sleep": 7}));
        panel.update(Msg::Tab(REST));
        // Lock, lock before sleep, screen off, dark after locking; the rest needs hardware.
        let stops = panel.stops();
        assert!(matches!(&stops[0][1], Some(Msg::Set("lock", v)) if v == 1));
        assert!(matches!(&stops[1][2], Some(Msg::Set("lock_sleep", v)) if v == false));
        panel.draft = json!({"lock": 1});
        let stops = panel.stops();
        assert!(matches!(&stops[0][0], Some(Msg::Reset("lock"))));
        let _ = panel.view();
        assert_eq!(Span(7).to_string(), "7분 뒤");
        assert_eq!(Span(120).to_string(), "2시간 뒤");
        panel.draft = json!({"sleep": 7});
    }

    #[test]
    fn errors_name_the_action_and_the_cause() {
        let stderr = "Error:   × error loading config\n  ├─▶ error parsing\n\n\
                      Error:   × unknown unit, only numbers\n   ╭─[a.kdl:2:1]";
        assert_eq!(reason(stderr), "unknown unit, only numbers");
        assert_eq!(reason("\n  plain words\nmore"), "plain words");
        let problem = Problem::from(anyhow!(stderr).context("저장하지 못했습니다"));
        assert_eq!(
            problem.line,
            "저장하지 못했습니다: unknown unit, only numbers"
        );
        assert!(problem.full.contains("a.kdl:2:1"));
        assert_eq!(brief("가나다", 4), "가나…");
        assert_eq!(brief("가나", 4), "가나");
    }

    fn two_monitors(width: i32) -> Outputs {
        serde_json::from_value(json!({
            "DP-1":{"current_mode":0,"modes":[
                        {"width":1920,"height":1080,"refresh_rate":60000},
                        {"width":1280,"height":720,"refresh_rate":60000}],
                    "logical":{"x":0,"y":0,"width":width,"height":1080,"scale":1.0}},
            "eDP-1":{"logical":{"x":-960,"y":0,"width":960,"height":540,"scale":2.0}},
        }))
        .unwrap()
    }

    #[test]
    fn battery_percentage_saves_without_changing_the_compositor() {
        let fixture = Fixture::new();
        let original = json!({"other": 1});
        fs::write(fixture.0.join("settings.json"), original.to_string()).unwrap();
        let mut panel = fixture.panel(original);
        assert!(!enabled(&panel.draft, "battery_percentage"));
        for on in [true, false] {
            panel.update(Msg::Set("battery_percentage", json!(on)));
            assert_eq!(
                read_settings(&fixture.0).unwrap(),
                json!({"other": 1, "battery_percentage": on})
            );
            assert!(!fixture.0.join("settings.kdl").exists());
        }
        panel.update(Msg::AskReset);
        panel.update(Msg::Confirm(true));
        assert_eq!(read_settings(&fixture.0).unwrap(), json!({"other": 1}));
    }

    #[test]
    fn brightness_belongs_only_to_the_active_laptop_panel() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel(json!({}));
        panel.displays = two_monitors(1920);
        let has_brightness = |panel: &Settings, name: &str| {
            let (name, output) = panel.displays.get_key_value(name).unwrap();
            panel
                .screen(name, output)
                .1
                .into_iter()
                .any(|row| matches!(row.keys, Some([Some(Msg::Brightness(_)), _, _])))
        };
        assert!(!has_brightness(&panel, "eDP-1"));
        panel.brightness = Some(50);
        assert!(has_brightness(&panel, "eDP-1"));
        assert!(!has_brightness(&panel, "DP-1"));
        panel.remote = true;
        assert!(!has_brightness(&panel, "eDP-1"));
        panel.remote = false;
        panel.displays.get_mut("eDP-1").unwrap().logical = None;
        assert!(!has_brightness(&panel, "eDP-1"));
    }

    #[test]
    fn brightness_keys_are_bounded_and_never_save_a_display_mode() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel(json!({}));
        panel.displays = two_monitors(1920);
        for (value, down, up) in [(4, MIN_BRIGHTNESS, 9), (55, 50, 60), (98, 93, 100)] {
            panel.brightness = Some(value);
            let keys = panel
                .stops()
                .into_iter()
                .find(|keys| matches!(keys[0], Some(Msg::Brightness(_))))
                .unwrap();
            assert!(matches!(keys[0], Some(Msg::Brightness(v)) if v == down));
            assert!(matches!(keys[1], Some(Msg::Brightness(v)) if v == up));
            panel.update(keys[1].clone().unwrap());
            assert!(!panel.asking() && panel.save_at.is_none());
        }
        panel.brightness_failed("화면 밝기를 바꾸지 못했습니다");
        assert!(panel.problem.as_ref().unwrap().line.contains("화면 밝기"));
        panel.update(Msg::Brightness(75));
        assert!(panel.problem.is_none());
        panel.update(Msg::Save);
        assert_eq!(panel.draft, json!({}));
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
    }

    #[test]
    fn choosing_the_current_resolution_asks_nothing() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel(json!({}));
        panel.displays = two_monitors(1920);
        let now = panel.displays["DP-1"].mode().unwrap().clone();
        panel.update(Msg::Mode("DP-1".into(), now));
        assert!(!panel.asking() && panel.problem.is_none());
    }

    #[test]
    fn attached_monitors_move_when_their_neighbour_changes() {
        if !has_niri() {
            return;
        }
        let fixture = Fixture::new();
        let saved = json!({"screens": {"eDP-1": {"side": "right", "of": "DP-1", "at": [1920, 0]}}});
        fs::write(fixture.0.join("settings.json"), saved.to_string()).unwrap();
        let mut panel = fixture.panel(saved.clone());
        panel.displays = two_monitors(1920);
        panel.see(two_monitors(1920)).unwrap();
        assert_eq!(read_settings(&fixture.0).unwrap(), saved);
        panel.see(two_monitors(2560)).unwrap();
        assert_eq!(
            read_settings(&fixture.0).unwrap()["screens"]["eDP-1"]["at"],
            json!([2560, 0])
        );
    }

    #[test]
    fn every_row_has_a_keyboard_stop_that_does_what_the_mouse_does() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel(json!({"gaps": 40}));
        panel.displays = two_monitors(1920);
        panel.update(Msg::Tab(1));
        let stops = panel.stops();
        // Seven rows, the reset button, the tabs, the editor and the guide.
        assert_eq!(stops.len(), 7 + 1 + TABS.len() + 2);
        assert!(matches!(stops[0][1], Some(Msg::Slider("dock_scale", 105))));
        assert!(matches!(&stops[1][2], Some(Msg::Set("dock_running", v)) if v == false));
        assert!(matches!(stops[2][1], Some(Msg::Slider("gaps", 40))));
        assert!(matches!(stops[2][2], Some(Msg::Reset("gaps"))));
        assert!(matches!(&stops[5][1], Some(Msg::Set("width", v)) if v == "0.66667"));
        assert!(matches!(&stops[6][2], Some(Msg::Set("motion", v)) if v == false));
        let _ = panel.key(Named::Tab, true);
        assert_eq!(panel.focus, Some(0));
        let _ = panel.key(Named::Tab, true);
        assert_eq!(panel.focus, Some(stops.len() - 1));
        let _ = panel.key(Named::ArrowDown, false);
        assert_eq!(panel.focus, Some(0));
    }
}
