//! Native settings panel. settings.json is the user's sparse set of overrides.
//! The generated KDL is only replaced after niri accepts the candidate file.
use anyhow::{Context, Result, ensure};
use iced::widget::{
    button, column, container, pick_list, row, scrollable, slider, space, text, text_input, toggler,
};
use iced::{Alignment, Element, Fill};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env, fmt, fs,
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TABS: [&str; 6] = ["화면", "창", "마우스", "키보드", "기본 앱", "네트워크"];
const SCALES: [i32; 5] = [100, 125, 150, 175, 200];
const WIDTHS: [(&str, &str); 4] = [
    ("0.33333", "⅓"),
    ("0.5", "½"),
    ("0.66667", "⅔"),
    ("1.0", "전체"),
];
const SCHEMES: [(&str, &str); 3] = [
    ("prefer-light", "라이트"),
    ("prefer-dark", "다크"),
    ("default", "시스템 기본값"),
];
const INTERFACE: &str = "org.gnome.desktop.interface";
const HEADER: &str = "// niri-desktop 설정 앱이 관리합니다. 설정을 바꾸면 이 파일을 다시 씁니다.";
const LEGACY_HEADER: &str =
    "// 설정 앱(settings/niri-settings)이 쓴다. 직접 고쳐도 설정 앱에서 바꾸면 덮어쓴다";
const DEFAULTS: [(&str, &[&str]); 7] = [
    (
        "웹 브라우저",
        &[
            "x-scheme-handler/https",
            "x-scheme-handler/http",
            "text/html",
        ],
    ),
    ("폴더", &["inode/directory"]),
    (
        "사진",
        &["image/png", "image/jpeg", "image/webp", "image/gif"],
    ),
    ("동영상", &["video/mp4", "video/x-matroska", "video/webm"]),
    ("음악", &["audio/mpeg", "audio/flac", "audio/ogg"]),
    ("PDF 문서", &["application/pdf"]),
    ("텍스트 파일", &["text/plain"]),
];

#[derive(Debug, Clone)]
pub enum Msg {
    Network(crate::network::Msg),
    Close,
    Guide,
    Wallpaper,
    Tick,
    Tab(usize),
    Slider(&'static str, i32),
    Set(&'static str, Value),
    Save,
    Type(String),
    Scheme(&'static str),
    Refresh,
    Scale(String, i32),
    Power(String, bool),
    Mode(String, Mode),
    Place(String, &'static str),
    Confirm(bool),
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
    s[key]
        .as_bool()
        .unwrap_or(matches!(key, "motion" | "tap" | "pad_natural"))
}

fn built_in(name: &str) -> bool {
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
    ensure!(
        output.status.success(),
        "{program} 실행 실패 · {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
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
        file.sync_all()?;
        Ok(staged)
    }

    fn commit(self, target: &Path) -> Result<()> {
        ensure!(!target.is_symlink(), "심볼릭 링크를 덮어쓰지 않았습니다");
        Ok(fs::rename(&self.0, target)?)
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
    if kdl(before) == rendered {
        return pending_json.commit(&target);
    }
    let path = dir.join("settings.kdl");
    let previous = read_optional(&path)?;
    if let Some(text) = &previous {
        ensure!(
            matches!(text.lines().next(), Some(HEADER | LEGACY_HEADER)) || text.trim().is_empty(),
            "직접 작성한 settings.kdl을 보호하기 위해 저장을 취소했습니다"
        );
    }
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

#[derive(Debug, Deserialize)]
struct Logical {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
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
}

type Outputs = BTreeMap<String, Output>;

fn outputs() -> Result<Outputs> {
    Ok(serde_json::from_str(&run(
        "niri",
        &["msg", "--json", "outputs"],
    )?)?)
}

fn remote_session() -> bool {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    name: String,
    id: String,
}

impl fmt::Display for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

#[derive(Default)]
struct Choices {
    selected: Option<App>,
    apps: Vec<App>,
}

impl Choices {
    fn finish(&mut self) {
        if let Some(app) = &self.selected
            && !self.apps.contains(app)
        {
            self.apps.push(app.clone());
        }
        self.apps
            .sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        // Distinguish an OS package and a Flatpak with the same display name.
        for group in self.apps.chunk_by_mut(|a, b| a.name == b.name) {
            if group.len() > 1 {
                for app in group {
                    app.name = format!("{} ({})", app.name, app.id.trim_end_matches(".desktop"));
                    if self.selected.as_ref().is_some_and(|a| a.id == app.id) {
                        self.selected = Some(app.clone());
                    }
                }
            }
        }
    }
}

fn desktop_entry(source: &str) -> Option<(&str, &str)> {
    let mut name = None;
    let mut korean = None;
    let mut types = "";
    let mut application = false;
    let mut section = false;
    for line in source.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line == "[Desktop Entry]";
            continue;
        }
        if !section {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "Hidden" | "NoDisplay" if value == "true" => return None,
                "Name" => name = Some(value),
                "Name[ko]" | "Name[ko_KR]" => korean = Some(value),
                "Type" => application = value == "Application",
                "MimeType" => types = value,
                _ => (),
            }
        }
    }
    application.then_some((korean.or(name)?, types))
}

// xdg-mime returns an ID. Match it against installed entries, prioritizing user
// overrides and including the current default even if it has no MimeType line.
fn app_choices() -> Vec<Choices> {
    let mut choices: Vec<_> = DEFAULTS
        .iter()
        .map(|(_, types)| {
            let selected = run("xdg-mime", &["query", "default", types[0]])
                .ok()
                .filter(|s| s.ends_with(".desktop"))
                .map(|id| App {
                    name: id.trim_end_matches(".desktop").to_owned(),
                    id,
                });
            Choices {
                selected,
                apps: vec![],
            }
        })
        .collect();
    let system =
        env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut seen = HashSet::new();
    for data in dirs::data_dir()
        .into_iter()
        .chain(env::split_paths(&system))
    {
        let Ok(files) = fs::read_dir(data.join("applications")) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(id) = file.file_name().into_string() else {
                continue;
            };
            if !id.ends_with(".desktop") || id.starts_with('-') || !seen.insert(id.clone()) {
                continue;
            }
            let Ok(source) = fs::read_to_string(file.path()) else {
                continue;
            };
            let Some((name, types)) = desktop_entry(&source) else {
                continue;
            };
            for ((_, kinds), options) in DEFAULTS.iter().zip(&mut choices) {
                let selected = options.selected.as_ref().is_some_and(|a| a.id == id);
                if selected || types.split(';').any(|t| kinds.contains(&t)) {
                    let app = App {
                        name: name.into(),
                        id: id.clone(),
                    };
                    if selected {
                        options.selected = Some(app.clone());
                    }
                    options.apps.push(app);
                }
            }
        }
    }
    choices.iter_mut().for_each(Choices::finish);
    choices
}

fn scheme() -> String {
    run("gsettings", &["get", INTERFACE, "color-scheme"])
        .unwrap_or_default()
        .trim_matches('\'')
        .to_string()
}

pub struct Settings {
    pub network: crate::network::Network,
    dir: PathBuf,
    tab: usize,
    saved: Value,
    draft: Value,
    save_at: Option<Instant>,
    problem: Option<String>,
    trial: String,
    appearance: String,
    displays: Outputs,
    remote: bool,
    preview: Option<Preview>,
    refresh_at: Instant,
    settle: bool,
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
        let (saved, problem) = match read_settings(&dir) {
            Ok(value) => (value, None),
            Err(error) => (json!({}), Some(error.to_string())),
        };
        Self {
            dir,
            tab: 0,
            network: crate::network::Network::new(),
            draft: saved.clone(),
            saved,
            save_at: None,
            problem,
            trial: String::new(),
            appearance: scheme(),
            displays: outputs().unwrap_or_default(),
            remote: remote_session(),
            preview: None,
            refresh_at: Instant::now() + Duration::from_secs(3),
            settle: false,
            apps: vec![],
            loading: None,
        }
    }

    fn save(&mut self) -> Result<()> {
        self.save_at = None;
        if self.draft != self.saved {
            if let Err(e) = save(&self.dir, &self.saved, &self.draft) {
                self.draft = self.saved.clone();
                return Err(e);
            }
            self.saved = self.draft.clone();
        }
        Ok(())
    }

    fn refresh_soon(&mut self) {
        self.refresh_at = Instant::now() + Duration::from_millis(500);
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

    fn realign(&mut self) -> Result<()> {
        if let Some(screens) = self.draft["screens"].as_object_mut() {
            for (name, entry) in screens {
                let Some(side) = entry["side"].as_str() else {
                    continue;
                };
                let Some(other) = entry["of"].as_str() else {
                    continue;
                };
                let logical = |key: &str| self.displays.get(key).and_then(|d| d.logical.as_ref());
                if let (Some(mine), Some(anchor)) = (logical(name), logical(other)) {
                    entry["at"] = json!(beside(side, mine, anchor));
                }
            }
        }
        self.save()
    }

    fn preview(&mut self, name: String, mode: Option<Mode>) -> Result<()> {
        let display = self.displays.get(&name).context("화면을 찾지 못했습니다")?;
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
        self.preview = Some(Preview {
            name,
            revert,
            changes,
            deadline: Instant::now() + Duration::from_secs(12),
        });
        Ok(())
    }

    fn confirm(&mut self, accept: bool) -> Result<()> {
        if let Some(preview) = self.preview.take() {
            self.refresh_soon();
            if accept && Instant::now() < preview.deadline {
                if let Err(e) = self.change(&preview.name, preview.changes.clone()) {
                    preview.restore()?;
                    return Err(e);
                }
            } else {
                preview.restore()?;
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
            return Ok(());
        }
        if self.save_at.is_some_and(|at| at <= now) {
            self.save()?;
        }
        if self.loading.as_ref().is_some_and(JoinHandle::is_finished) {
            self.apps = self.loading.take().unwrap().join().unwrap_or_default();
        }
        if (self.tab == 0 || self.settle) && now >= self.refresh_at {
            self.refresh_at = now + Duration::from_secs(3);
            self.appearance = scheme();
            self.displays = outputs()?;
            if self.settle {
                self.settle = false;
                self.realign()?;
            }
        }
        Ok(())
    }

    pub fn update(&mut self, msg: Msg) {
        if !matches!(msg, Msg::Tick | Msg::Type(_) | Msg::Save) {
            self.problem = None;
        }
        if let Err(e) = self.apply(msg) {
            self.problem = Some(
                e.to_string()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(65)
                    .collect(),
            );
        }
    }

    fn apply(&mut self, msg: Msg) -> Result<()> {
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
            Msg::Tab(tab) if tab < TABS.len() => {
                self.save()?;
                self.tab = tab;
                self.refresh_at = Instant::now();
                if tab == 4 && self.apps.is_empty() && self.loading.is_none() {
                    self.loading = Some(thread::spawn(app_choices));
                }
            }
            Msg::Network(_) | Msg::Tab(_) => (),
            Msg::Slider(key, value) => {
                let (_, min, max, _) = range(key);
                self.draft[key] = json!(value.clamp(min, max));
                if key == "dock_scale" {
                    self.save()?;
                } else {
                    self.save_at = Some(Instant::now() + Duration::from_millis(150));
                }
            }
            Msg::Set(key, value) => {
                self.draft[key] = value;
                self.save()?;
            }
            Msg::Type(value) => self.trial = value,
            Msg::Scheme(name) => {
                run("gsettings", &["set", INTERFACE, "color-scheme", name])?;
                self.appearance = name.into();
            }
            Msg::Refresh => {
                self.displays = outputs()?;
                self.appearance = scheme();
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
                    remote_scale(&name, scale, previous)?;
                    self.refresh_soon();
                } else {
                    self.change(&name, json!({"scale": scale}))?;
                }
            }
            Msg::Power(name, true) => {
                run("niri", &["msg", "output", &name, "on"])?;
                self.change(&name, json!({"off": false}))?;
            }
            Msg::Power(name, false) => self.preview(name, None)?,
            Msg::Mode(name, mode) => self.preview(name, Some(mode))?,
            Msg::Place(name, side) => self.position(&name, side)?,
            Msg::Confirm(keep) => self.confirm(keep)?,
            Msg::Default(index, app) => {
                let choices = self
                    .apps
                    .get_mut(index)
                    .context("앱 종류를 확인해 주세요")?;
                ensure!(choices.apps.contains(&app), "설치된 앱을 선택해 주세요");
                let mut args = vec!["default", app.id.as_str()];
                args.extend_from_slice(DEFAULTS[index].1);
                run("xdg-mime", &args)?;
                choices.selected = Some(app);
            }
        }
        Ok(())
    }

    fn slider(&self, key: &'static str, title: &'static str) -> Element<'static, Msg> {
        let (_, min, max, step) = range(key);
        let value = number(&self.draft, key);
        let label = match key {
            "dock_scale" | "wheel" => format!("{value}%"),
            "speed" if value > 0 => format!("+{value}"),
            "speed" => value.to_string(),
            "delay" => format!("{:.2}초", value as f32 / 1000.),
            "rate" => format!("{value}회/초"),
            _ => format!("{value} px"),
        };
        line(
            title,
            row![
                slider(min..=max, value, move |value| Msg::Slider(key, value))
                    .step(step)
                    .on_release(Msg::Save)
                    .width(194),
                text(label).size(14).width(66).align_x(Alignment::End),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
    }

    fn toggle(&self, key: &'static str, title: &'static str) -> Element<'static, Msg> {
        line(
            title,
            toggler(enabled(&self.draft, key))
                .size(21)
                .on_toggle(move |v| Msg::Set(key, json!(v))),
        )
    }

    fn windows(&self) -> Element<'_, Msg> {
        let width = self.draft["width"].as_str().unwrap_or("0.5");
        let widths = WIDTHS
            .into_iter()
            .fold(row![].spacing(5), |r, (id, label)| {
                r.push(choice(label, width == id, Msg::Set("width", json!(id))))
            });
        column![
            self.slider("dock_scale", "독 크기"),
            self.slider("gaps", "창 사이 간격"),
            self.slider("ring", "테두리 두께"),
            self.slider("corner", "모서리 반경"),
            line("새 창 너비", widths),
            self.toggle("motion", "애니메이션"),
        ]
        .spacing(8)
        .into()
    }

    fn pointer(&self) -> Element<'_, Msg> {
        let cursor = self.draft["cursor"].as_u64().unwrap_or(24);
        let sizes = [(24, "1×"), (36, "1.5×"), (48, "2×")]
            .into_iter()
            .fold(row![].spacing(5), |r, (id, label)| {
                r.push(choice(label, cursor == id, Msg::Set("cursor", json!(id))))
            });
        column![
            line("커서 크기", sizes),
            self.slider("wheel", "스크롤 속도"),
            self.slider("speed", "포인터 속도"),
            self.toggle("natural", "마우스 자연 스크롤"),
            self.toggle("left", "왼손잡이 모드"),
            self.toggle("pad_natural", "터치패드 자연 스크롤"),
            self.toggle("tap", "탭하여 클릭"),
        ]
        .spacing(8)
        .into()
    }

    fn keyboard(&self) -> Element<'_, Msg> {
        column![
            self.slider("delay", "반복 대기 시간"),
            self.slider("rate", "키 반복 속도"),
            line(
                "입력 테스트",
                text_input("키를 길게 눌러 보세요", &self.trial)
                    .size(15)
                    .width(270)
                    .padding(9)
                    .on_input(Msg::Type)
            ),
        ]
        .spacing(8)
        .into()
    }

    fn defaults(&self) -> Element<'_, Msg> {
        if self.loading.is_some() {
            return text("설치된 앱을 확인하고 있습니다…").size(15).into();
        }
        let mut items = column![].spacing(8);
        for (i, options) in self.apps.iter().enumerate() {
            let selector: Element<'_, Msg> = if options.apps.is_empty() {
                text("사용 가능한 앱 없음").size(14).into()
            } else {
                pick_list(
                    options.apps.as_slice(),
                    options.selected.as_ref(),
                    move |app| Msg::Default(i, app),
                )
                .placeholder("앱 선택")
                .width(270)
                .text_size(14)
                .padding(8)
                .into()
            };
            items = items.push(line(DEFAULTS[i].0, selector));
        }
        items.into()
    }

    fn screens(&self) -> Element<'_, Msg> {
        let mut content = column![].spacing(12);
        if self.displays.is_empty() {
            content = content.push(line(
                "연결된 화면이 없습니다",
                button("다시 찾기").on_press(Msg::Refresh),
            ));
        }
        for (name, output) in &self.displays {
            let remote = self.remote && name != "winit";
            let label = if remote {
                "맥에서 보는 화면"
            } else if name == "winit" {
                "창 안의 화면"
            } else if built_in(name) {
                "노트북 화면"
            } else {
                output
                    .model
                    .as_deref()
                    .filter(|model| *model != "Unknown")
                    .unwrap_or(name)
            };
            let mut heading = row![text(label).size(17).width(Fill)].align_y(Alignment::Center);
            if let Some(logical) = &output.logical {
                let (w, h) = output.mode().map(|m| (m.width, m.height)).unwrap_or((
                    (logical.width as f64 * logical.scale).round() as u32,
                    (logical.height as f64 * logical.scale).round() as u32,
                ));
                heading = heading.push(text(format!("{w} × {h}")).size(14));
            }
            if !remote
                && !built_in(name)
                && self.displays.len() > 1
                && (output.logical.is_none() || self.active() > 1)
            {
                heading = heading.push(
                    toggler(output.logical.is_some())
                        .size(21)
                        .on_toggle(move |on| Msg::Power(name.clone(), on)),
                );
            }
            content = content.push(container(heading).padding([8, 12]));
            if let Some(logical) = &output.logical {
                let selected = SCALES
                    .into_iter()
                    .min_by_key(|v| (*v - (logical.scale * 100.).round() as i32).abs());
                let scales = SCALES.into_iter().fold(row![].spacing(4), |r, value| {
                    r.push(choice(
                        format!("{value}%"),
                        selected == Some(value),
                        Msg::Scale(name.clone(), value),
                    ))
                });
                content = content.push(line("배율", scales));
                if remote {
                    content =
                        content.push(text("   다음 원격 접속에도 이 배율을 사용합니다.").size(13));
                } else {
                    if !output.modes.is_empty() && name != "winit" {
                        content = content.push(line(
                            "해상도",
                            pick_list(output.modes.as_slice(), output.mode(), move |mode| {
                                Msg::Mode(name.clone(), mode)
                            })
                            .placeholder("자동")
                            .width(270)
                            .text_size(14)
                            .padding(8),
                        ));
                    }
                    if self.active() > 1 {
                        let positions = [
                            ("left", "왼쪽"),
                            ("up", "위"),
                            ("down", "아래"),
                            ("right", "오른쪽"),
                        ]
                        .into_iter()
                        .fold(row![].spacing(4), |r, (side, title)| {
                            r.push(choice(
                                title,
                                self.draft["screens"][name]["side"] == side,
                                Msg::Place(name.clone(), side),
                            ))
                        });
                        content = content.push(line("화면 배치", positions));
                    }
                }
            }
        }
        let colors = SCHEMES
            .into_iter()
            .fold(row![].spacing(5), |r, (id, title)| {
                r.push(choice(title, self.appearance == id, Msg::Scheme(id)))
            });
        content.push(line("색상 모드", colors)).into()
    }

    pub fn view(&self) -> Element<'_, Msg> {
        if let Some(preview) = &self.preview {
            let left = preview
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f32()
                .ceil();
            return container(
                column![
                    text("화면 설정을 유지할까요?").size(23),
                    text(format!("{left:.0}초 후에 이전 설정으로 돌아갑니다.")).size(16),
                    row![
                        button("되돌리기")
                            .style(button::secondary)
                            .padding([10, 20])
                            .on_press(Msg::Confirm(false)),
                        button("유지하기")
                            .padding([10, 20])
                            .on_press(Msg::Confirm(true))
                    ]
                    .spacing(12)
                ]
                .spacing(22)
                .align_x(Alignment::Center),
            )
            .center(Fill)
            .into();
        }
        let mut navigation = column![].width(113).spacing(7);
        for (index, title) in TABS.iter().enumerate() {
            navigation = navigation.push(
                button(
                    row![
                        text(["󰍹", "󰖲", "󰍽", "󰌌", "󰀻", "󰖩"][index])
                            .font(iced::Font::with_name("FiraCode Nerd Font Propo"))
                            .size(16),
                        text(*title).size(15)
                    ]
                    .spacing(9)
                    .align_y(Alignment::Center),
                )
                .padding([10, 9])
                .width(Fill)
                .style(if index == self.tab {
                    button::primary
                } else {
                    button::text
                })
                .on_press(Msg::Tab(index)),
            );
        }
        navigation = navigation.push(space().height(Fill)).push(
            button(text("꾸미기").size(15))
                .width(Fill)
                .padding([11, 16])
                .style(button::subtle)
                .on_press(Msg::Wallpaper),
        );
        let controls = match self.tab {
            1 => self.windows(),
            2 => self.pointer(),
            3 => self.keyboard(),
            4 => self.defaults(),
            5 => self.network.view().map(Msg::Network),
            _ => self.screens(),
        };
        let mut panel = column![
            scrollable(
                container(controls)
                    .width(Fill)
                    .padding(iced::Padding::default().right(12))
            )
            .height(Fill)
        ]
        .spacing(10)
        .width(Fill);
        if let Some(message) = &self.problem {
            panel = panel.push(text(message).size(13).style(text::danger));
        }
        panel = panel.push(
            button(
                row![text("단축키 안내").size(16).width(Fill), text("›").size(18)]
                    .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([10, 16])
            .style(button::subtle)
            .on_press(Msg::Guide),
        );
        let title = if self.tab == 2 {
            "마우스와 터치패드"
        } else {
            TABS[self.tab]
        };
        let header = row![
            text("설정").size(23).width(130),
            text(title).size(20).width(Fill),
            button(text("×").size(23))
                .style(button::text)
                .padding([1, 10])
                .on_press(Msg::Close),
        ]
        .align_y(Alignment::Center);
        container(column![header, row![navigation, panel].spacing(17).height(Fill)].spacing(18))
            .padding(22)
            .width(Fill)
            .height(Fill)
            .into()
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        let _ = self.confirm(false);
        let _ = self.save();
    }
}

fn choice(label: impl Into<String>, selected: bool, action: Msg) -> Element<'static, Msg> {
    button(text(label.into()).size(14))
        .padding([7, 11])
        .style(if selected {
            button::primary
        } else {
            button::secondary
        })
        .on_press(action)
        .into()
}

fn line<'a>(title: &'static str, control: impl Into<Element<'a, Msg>>) -> Element<'a, Msg> {
    container(
        row![text(title).size(15).width(Fill), control.into()]
            .align_y(Alignment::Center)
            .spacing(6),
    )
    .center_y(52)
    .width(Fill)
    .padding([6, 14])
    .style(container::rounded_box)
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
            Settings {
                dir: self.0.clone(),
                tab: 0,
                network: crate::network::Network::new(),
                draft: saved.clone(),
                saved,
                save_at: None,
                problem: None,
                trial: String::new(),
                appearance: "default".into(),
                displays: Outputs::new(),
                remote: false,
                preview: None,
                refresh_at: Instant::now() + Duration::from_secs(60),
                settle: false,
                apps: vec![],
                loading: None,
            }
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
            assert!(panel.problem.is_none(), "{:?}", panel.problem);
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
    fn installed_packages_with_same_name_are_distinguishable() {
        let native = App {
            name: "Chrome".into(),
            id: "google-chrome.desktop".into(),
        };
        let other = App {
            name: "Chrome".into(),
            id: "com.google.Chrome.desktop".into(),
        };
        let mut options = Choices {
            selected: Some(native.clone()),
            apps: vec![native, other],
        };
        options.finish();
        assert_eq!(options.apps.len(), 2);
        assert_eq!(options.apps[0].name, "Chrome (com.google.Chrome)");
        assert_eq!(
            options.selected.as_ref().unwrap().name,
            "Chrome (google-chrome)"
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
        panel.apps = DEFAULTS.iter().map(|_| Choices::default()).collect();
        for tab in 0..TABS.len() {
            panel.update(Msg::Tab(tab));
            let _ = panel.view();
        }
        panel.update(Msg::Type("키보드 입력".into()));
        assert_eq!(panel.trial, "키보드 입력");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
    }

    #[test]
    fn desktop_choice_uses_korean_name_and_ignores_action_sections() {
        let entry = "[Desktop Entry]\nName=Viewer\nName[ko]=사진 보기\nType=Application\nMimeType=image/png;image/jpeg;\n[Desktop Action Add]\nName[ko]=추가";
        assert_eq!(
            desktop_entry(entry),
            Some(("사진 보기", "image/png;image/jpeg;"))
        );
        assert!(
            desktop_entry("[Desktop Entry]\nName=App\nType=Application\nNoDisplay=true").is_none()
        );
        assert!(desktop_entry("[Desktop Entry]\nName=Folder\nType=Directory").is_none());
    }
}
