//! Niri launcher and dock. Desktop IDs are kept intact when GNOME favorites
//! contain applications that are hidden or not installed in this session.
use iced::{
    Alignment, Border, Element,
    Length::Fill,
    Task, Theme, border, mouse,
    widget::{
        Column, Row, button, column, container, image, mouse_area, operation, responsive, row,
        scrollable, svg, text, text_input,
    },
};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, RwLock},
    time::Duration,
};

const INPUT: &str = "search-input";
const RESULTS: &str = "search-results";
const RESULT_HEIGHT: f32 = 46.0;
const SCHEMA: &str = "org.gnome.shell";
const FAVORITES: &str = "favorite-apps";

#[derive(Debug, Clone)]
pub enum Msg {
    Guide,
    Search,
    Add,
    Close,
    Settings,
    Wallpaper,
    Control,
    Up,
    Down,
    Submit,
    Query(String),
    Choose(usize),
    Press(usize),
    Hover(Option<usize>),
    Release(usize),
    DropOutside,
    Unpin(usize),
    RemoveDragged,
    Done,
}

#[derive(Clone)]
enum Action {
    App {
        path: PathBuf,
        aliases: Vec<String>,
        dbus: bool,
    },
    Panel(Msg),
    Shortcut(Vec<String>),
    Terminal,
}

struct Entry {
    name: String,
    detail: String,
    desktop_id: Option<String>,
    icon: Option<PathBuf>,
    action: Action,
    words: String,
    keys: String,
}

impl Entry {
    fn new(name: String, detail: String, icon: &str, action: Action) -> Self {
        let mut entry = Self {
            name,
            detail,
            desktop_id: None,
            icon: icon_for(icon),
            action,
            words: String::new(),
            keys: String::new(),
        };
        entry.index("");
        entry
    }

    fn index(&mut self, extra: &str) {
        self.words =
            format!("{} {} {} {extra}", self.name, self.detail, self.kind()).to_lowercase();
        self.keys = keyboard_keys(&self.words).replace(' ', "");
    }

    fn kind(&self) -> &'static str {
        match self.action {
            Action::Terminal => "명령어",
            Action::Shortcut(_) => "단축키",
            _ if self.desktop_id.is_some() => "앱",
            _ => "단축키",
        }
    }

    fn score(&self, terms: &[(String, String)]) -> Option<usize> {
        let mut score = 0;
        for (literal, typed) in terms {
            score += if self.words.starts_with(literal) {
                0
            } else if self.words.contains(literal) {
                2
            } else if typed.len() > 1 && self.keys.contains(typed) {
                4
            } else {
                return None;
            };
        }
        Some(score)
    }
}

// Map Hangul syllables and uncombined jamo to the same two-set keyboard keys.
fn keyboard_keys(text: &str) -> String {
    const FIRST: &[u8] = b"rrseefaqqttdwwczxvg";
    const VOWEL: [&str; 21] = [
        "k", "o", "i", "o", "j", "p", "u", "p", "h", "hk", "ho", "hl", "y", "n", "nj", "np", "nl",
        "b", "m", "ml", "l",
    ];
    const LAST: [&str; 28] = [
        "", "r", "r", "rt", "s", "sw", "sg", "e", "f", "fr", "fa", "fq", "ft", "fx", "fv", "fg",
        "a", "q", "qt", "t", "t", "d", "w", "c", "z", "x", "v", "g",
    ];
    const JAMO: [&str; 30] = [
        "r", "r", "rt", "s", "sw", "sg", "e", "e", "f", "fr", "fa", "fq", "ft", "fx", "fv", "fg",
        "a", "q", "q", "qt", "t", "t", "d", "w", "w", "c", "z", "x", "v", "g",
    ];
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let code = c as usize;
        match code {
            0xac00..=0xd7a3 => {
                let n = code - 0xac00;
                out.push(FIRST[n / 588] as char);
                out.push_str(VOWEL[(n / 28) % 21]);
                out.push_str(LAST[n % 28]);
            }
            0x3131..=0x314e => out.push_str(JAMO[code - 0x3131]),
            0x314f..=0x3163 => out.push_str(VOWEL[code - 0x314f]),
            _ => out.push(c.to_ascii_lowercase()),
        }
    }
    out
}

fn data_dirs() -> Vec<PathBuf> {
    let mut roots: Vec<_> = dirs::data_dir().into_iter().collect();
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".local/share/flatpak/exports/share"));
    }
    roots.extend(
        env::split_paths(&env::var_os("XDG_DATA_DIRS").unwrap_or_default())
            .filter(|p| p.is_absolute()),
    );
    roots.extend(
        [
            "/usr/local/share",
            "/usr/share",
            "/var/lib/flatpak/exports/share",
            "/var/lib/snapd/desktop",
        ]
        .map(PathBuf::from),
    );
    let mut seen = HashSet::new();
    roots.retain(|p| seen.insert(p.clone()));
    roots
}

fn icon_files() -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    let mut add = |dir: PathBuf| {
        for file in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = file.path();
            if matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("svg" | "png" | "webp")
            ) && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                found.entry(stem.to_lowercase()).or_insert(path);
            }
        }
    };
    for base in data_dirs() {
        let icons = base.join("icons");
        if !icons.is_dir() {
            continue;
        }
        for theme in ["Yaru", "hicolor", "Adwaita"] {
            for size in [
                "64x64", "48x48", "scalable", "128x128", "96x96", "256x256", "32x32", "512x512",
                "24x24", "16x16",
            ] {
                let size = icons.join(theme).join(size);
                add(size.join("apps"));
                if size.ends_with("scalable") || size.ends_with("48x48") {
                    for group in ["actions", "devices", "categories", "places", "mimetypes"] {
                        add(size.join(group));
                    }
                }
            }
        }
        add(icons);
        add(base.join("pixmaps"));
    }
    if let Some(home) = dirs::home_dir() {
        add(home.join(".icons"));
    }
    found
}

static ICONS: LazyLock<HashMap<String, PathBuf>> = LazyLock::new(icon_files);
static APP_ICONS: LazyLock<RwLock<HashMap<String, PathBuf>>> = LazyLock::new(RwLock::default);

/// Resolve an app_id, startup class, desktop ID or themed icon name.
pub fn icon_for(app_id: &str) -> Option<PathBuf> {
    if app_id.starts_with('/') {
        let p = PathBuf::from(app_id);
        return p.is_file().then_some(p);
    }
    let key = app_id.trim_end_matches(".desktop").to_lowercase();
    APP_ICONS
        .read()
        .ok()?
        .get(&key)
        .or_else(|| ICONS.get(&key))
        .or_else(|| ICONS.get(key.rsplit('.').next()?))
        .cloned()
}

fn localized_name(id: &str, fallback: &str) -> String {
    match id {
        "org.gnome.Nautilus" => "파일",
        "org.gnome.Calculator" => "계산기",
        "org.gnome.TextEditor" => "텍스트 편집기",
        "org.gnome.SystemMonitor" | "gnome-system-monitor" => "시스템 감시",
        "org.gnome.Calendar" => "달력",
        "org.gnome.clocks" => "시계",
        "org.gnome.Settings" => "그놈 설정",
        "niri-settings" => "설정",
        "niri-wallpaper" => "꾸미기",
        _ => fallback,
    }
    .to_owned()
}

fn aliases_for(name: &str) -> &'static str {
    let name = name.to_lowercase();
    // Chrome web apps ship separate desktop files and are not the browser.
    if name.starts_with("chrome-") {
        return "";
    }
    for (id, words) in [
        ("chrome", "크롬 구글 브라우저"),
        ("firefox", "파이어폭스 불여우 브라우저"),
        ("discord", "디스코드"),
        ("ghostty", "터미널 고스티"),
        ("vlc", "브이엘씨 동영상"),
        ("mpv", "동영상"),
        ("nautilus", "파일 관리자 탐색기"),
        ("qbittorrent", "큐빗토렌트 토렌트"),
        ("libreoffice-writer", "라이터 워드 문서"),
        ("libreoffice-calc", "칼크 엑셀"),
        ("libreoffice-impress", "임프레스 파워포인트 발표"),
        ("libreoffice-draw", "드로우"),
        ("niri-settings", "독 크기 시스템 설정"),
        ("podbag", "팟백"),
        ("firecrab", "파이어크랩"),
        ("orca-ide", "오르카"),
        ("steam", "스팀"),
        ("spotify", "스포티파이"),
        ("slack", "슬랙"),
        ("zoom", "줌"),
        ("obs", "녹화 방송"),
        ("gimp", "김프"),
        ("code", "코드 편집기"),
    ] {
        if name.contains(id) {
            return words;
        }
    }
    ""
}

fn desktop_entry(path: PathBuf, id: &str, source: &str) -> Option<Entry> {
    let fields: HashMap<&str, &str> = source
        .lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1)
        .map(str::trim)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .collect();
    let get = |key: &str| fields.get(key).copied().unwrap_or("");
    let visible = |list: &str| list.split(';').any(|d| d.eq_ignore_ascii_case("niri"));
    if get("Type") != "Application"
        || get("Hidden") == "true"
        || get("NoDisplay") == "true"
        || (!get("OnlyShowIn").is_empty() && !visible(get("OnlyShowIn")))
        || visible(get("NotShowIn"))
    {
        return None;
    }
    let stem = id.trim_end_matches(".desktop");
    let name = ["Name[ko_KR]", "Name[ko]", "Name"]
        .into_iter()
        .map(get)
        .find(|s| !s.is_empty())?;
    let aliases = [
        stem,
        get("StartupWMClass"),
        get("Exec")
            .split_whitespace()
            .next()
            .filter(|_| !stem.starts_with("chrome-"))
            .and_then(|cmd| Path::new(cmd.trim_matches('"')).file_name()?.to_str())
            .filter(|cmd| {
                !matches!(
                    *cmd,
                    "env" | "sh" | "bash" | "flatpak" | "snap" | "python3" | "gtk-launch"
                )
            })
            .unwrap_or(""),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .map(str::to_lowercase)
    .collect::<Vec<_>>();
    let icon = icon_for(get("Icon")).or_else(|| icon_for(stem));
    if let Some(file) = &icon
        && let Ok(mut map) = APP_ICONS.write()
    {
        for alias in &aliases {
            map.insert(alias.clone(), file.clone());
        }
    }
    let action = match stem {
        "niri-settings" => Action::Panel(Msg::Settings),
        "niri-wallpaper" => Action::Panel(Msg::Wallpaper),
        "niri-control" => Action::Panel(Msg::Control),
        "niri-hotkeys" => Action::Panel(Msg::Guide),
        _ => Action::App {
            path,
            aliases,
            dbus: get("DBusActivatable") == "true",
        },
    };
    let mut entry = Entry::new(
        localized_name(stem, name),
        get("GenericName[ko]").to_string(),
        "application-x-executable",
        action,
    );
    entry.desktop_id = Some(id.to_owned());
    entry.icon = icon.or(entry.icon);
    entry.index(&format!(
        "{} {} {} {} {} {}",
        stem,
        get("Name"),
        get("GenericName"),
        get("Keywords[ko]"),
        get("Keywords"),
        aliases_for(stem)
    ));
    Some(entry)
}

fn applications() -> Vec<Entry> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for root in data_dirs() {
        for file in fs::read_dir(root.join("applications"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Some(id) = file.file_name().to_str().map(String::from) else {
                continue;
            };
            if !id.ends_with(".desktop") || !seen.insert(id.clone()) {
                continue;
            }
            let path = file.path();
            if let Ok(source) = fs::read_to_string(&path)
                && let Some(app) = desktop_entry(path, &id, &source)
            {
                items.push(app);
            }
        }
    }
    for (id, label, icon, action, keywords) in [
        (
            "niri-settings.desktop",
            "설정",
            "preferences-system",
            Msg::Settings,
            "settings 화면 배율 독 크기 마우스 키보드",
        ),
        (
            "niri-wallpaper.desktop",
            "꾸미기",
            "preferences-desktop-wallpaper",
            Msg::Wallpaper,
            "wallpaper 배경 화면 테마 색상",
        ),
    ] {
        if !items.iter().any(|it| it.desktop_id.as_deref() == Some(id)) {
            let mut it = Entry::new(label.into(), String::new(), icon, Action::Panel(action));
            it.desktop_id = Some(id.into());
            it.index(keywords);
            items.push(it)
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name).then(a.desktop_id.cmp(&b.desktop_id)));
    items
}

fn commands() -> Vec<Entry> {
    let mut names = HashSet::new();
    let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(home) = dirs::home_dir() {
        paths.extend([home.join(".local/bin"), home.join(".cargo/bin")]);
    }
    for path in paths {
        for file in fs::read_dir(path).into_iter().flatten().flatten() {
            let Ok(name) = file.file_name().into_string() else {
                continue;
            };
            if !name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                || names.contains(&name)
            {
                continue;
            }
            if file
                .path()
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            {
                names.insert(name);
            }
        }
    }
    let mut names = names.into_iter().collect::<Vec<_>>();
    names.sort_unstable();
    names
        .into_iter()
        .map(|name| {
            Entry::new(
                name,
                "터미널에 입력".into(),
                "utilities-terminal",
                Action::Terminal,
            )
        })
        .collect()
}

fn key_label(key: &str) -> String {
    key.split('+')
        .map(|k| match k {
            "Mod" | "Super" => "⌘",
            "Shift" => "⇧",
            "Alt" => "⌥",
            "Ctrl" => "⌃",
            "Left" => "←",
            "Right" => "→",
            "Down" => "↓",
            "Up" => "↑",
            "Minus" => "-",
            "Equal" => "=",
            "Slash" => "/",
            "Page_Down" => "PgDn",
            "Page_Up" => "PgUp",
            "BracketLeft" => "[",
            "BracketRight" => "]",
            "Comma" => ",",
            "Period" => ".",
            "Escape" => "Esc",
            _ => k,
        })
        .collect()
}

fn action_label(action: &str) -> Option<&'static str> {
    Some(match action {
        "show-hotkey-overlay" => "단축키 안내 보기",
        "toggle-overview" => "전체 창 한눈에 보기",
        "close-window" => "창 닫기",
        "quit" => "로그아웃",
        "power-off-monitors" => "화면 끄기",
        "focus-column-left" => "왼쪽 창으로 이동",
        "focus-column-right" => "오른쪽 창으로 이동",
        "focus-window-down" => "아래 창으로 이동",
        "focus-window-up" => "위 창으로 이동",
        "focus-column-first" => "맨 왼쪽 창으로 이동",
        "focus-column-last" => "맨 오른쪽 창으로 이동",
        "move-column-left" => "창을 왼쪽으로 옮기기",
        "move-column-right" => "창을 오른쪽으로 옮기기",
        "move-window-down" => "창을 아래로 옮기기",
        "move-window-up" => "창을 위로 옮기기",
        "move-column-to-first" => "창을 맨 왼쪽으로 옮기기",
        "move-column-to-last" => "창을 맨 오른쪽으로 옮기기",
        "focus-monitor-left" => "왼쪽 모니터로 이동",
        "focus-monitor-right" => "오른쪽 모니터로 이동",
        "focus-monitor-down" => "아래 모니터로 이동",
        "focus-monitor-up" => "위 모니터로 이동",
        "move-column-to-monitor-left" => "창을 왼쪽 모니터로 옮기기",
        "move-column-to-monitor-right" => "창을 오른쪽 모니터로 옮기기",
        "move-column-to-monitor-down" => "창을 아래 모니터로 옮기기",
        "move-column-to-monitor-up" => "창을 위 모니터로 옮기기",
        "focus-workspace-down" => "아래 작업공간으로 이동",
        "focus-workspace-up" => "위 작업공간으로 이동",
        "move-column-to-workspace-down" => "창을 아래 작업공간으로 옮기기",
        "move-column-to-workspace-up" => "창을 위 작업공간으로 옮기기",
        "move-column-to-new-workspace-below" => "창을 아래 새 작업공간으로 옮기기",
        "move-column-to-new-workspace-above" => "창을 위 새 작업공간으로 옮기기",
        "move-workspace-down" => "작업공간을 아래로 옮기기",
        "move-workspace-up" => "작업공간을 위로 옮기기",
        "move-workspace-to-monitor-left" => "작업공간을 왼쪽 모니터로 옮기기",
        "move-workspace-to-monitor-right" => "작업공간을 오른쪽 모니터로 옮기기",
        "move-workspace-to-monitor-down" => "작업공간을 아래 모니터로 옮기기",
        "move-workspace-to-monitor-up" => "작업공간을 위 모니터로 옮기기",
        "focus-workspace" => "{}번 작업공간으로 이동",
        "move-column-to-workspace" => "창을 {}번 작업공간으로 옮기기",
        "consume-or-expel-window-left" => "왼쪽 열에 합치기/빼기",
        "consume-or-expel-window-right" => "오른쪽 열에 합치기/빼기",
        "consume-window-into-column" => "오른쪽 창을 이 열에 합치기",
        "expel-window-from-column" => "창을 열에서 빼기",
        "switch-preset-column-width" => "창 너비 바꾸기",
        "switch-preset-column-width-back" => "창 너비 거꾸로 바꾸기",
        "switch-preset-window-height" => "창 높이 바꾸기",
        "reset-window-height" => "창 높이 되돌리기",
        "maximize-column" => "창 최대화",
        "fullscreen-window" => "전체 화면",
        "maximize-window-to-edges" => "창을 화면 끝까지 최대화",
        "expand-column-to-available-width" => "남은 너비만큼 창 넓히기",
        "center-column" => "창을 가운데로",
        "center-visible-columns" => "보이는 창들을 가운데로",
        "set-column-width" => "창 너비 {}",
        "set-window-height" => "창 높이 {}",
        "toggle-window-floating" => "창 띄우기/타일로 되돌리기",
        "switch-focus-between-floating-and-tiling" => "띄운 창과 타일 창 오가기",
        "toggle-column-tabbed-display" => "열을 탭으로 보기",
        "toggle-touchpad" => "터치패드 켜기/끄기",
        "set-dynamic-cast-monitor" => "화면 공유에 이 모니터 보여주기",
        "set-dynamic-cast-window" => "화면 공유에 이 창 보여주기",
        "clear-dynamic-cast-target" => "화면 공유에서 가리기",
        "toggle-keyboard-shortcuts-inhibit" => "단축키를 앱에 넘기기 켜기/끄기",
        "focus-panel-next" => "다음 패널로 이동",
        "focus-panel-previous" => "이전 패널로 이동",
        "screenshot" => "화면 캡처 (영역 선택)",
        "screenshot-screen" => "화면 전체 캡처",
        "screenshot-window" => "창 캡처",
        _ => return None,
    })
}

fn shortcuts() -> Vec<Entry> {
    let dir = dirs::config_dir().unwrap_or_default().join("niri");
    let mut keys: HashMap<String, Vec<String>> = HashMap::new();
    for file in ["config.kdl", "native.kdl", "hotkeys-ko.kdl"] {
        let Ok(kdl) = fs::read_to_string(dir.join(file)) else {
            continue;
        };
        for line in kdl.lines().map(str::trim) {
            let Some((head, body)) = line.split_once('{') else {
                continue;
            };
            let Some(key) = head.split_whitespace().next() else {
                continue;
            };
            if key.starts_with('/') || key.contains("Scroll") || key.starts_with("XF86") {
                continue;
            }
            let key = if key == "release" { "Mod" } else { key };
            let Some((code, _)) = body.split_once('}') else {
                continue;
            };
            let code = code.trim().trim_end_matches(';').trim();
            let command = if code.starts_with("spawn") {
                if code.contains("ghostty") {
                    "ghostty"
                } else if code.contains("swaylock") {
                    "swaylock"
                } else if code.contains("niri-control") || code.contains(" control") {
                    "control"
                } else if code.contains("niri-hotkeys") || code.contains(" guide") {
                    "show-hotkey-overlay"
                } else {
                    continue;
                }
            } else {
                code
            };
            let group = keys.entry(command.to_string()).or_default();
            let label = key_label(key);
            if !group.contains(&label) {
                group.push(label);
            }
        }
    }
    keys.entry("show-hotkey-overlay".into())
        .or_insert_with(|| vec!["⌘⇧/".into()]);
    keys.entry("control".into())
        .or_insert_with(|| vec!["⌘⇧C".into()]);
    let mut list = Vec::new();
    for (command, labels) in keys {
        let mut parts = command.split_whitespace();
        let Some(verb) = parts.next() else { continue };
        let args: Vec<_> = parts.map(|arg| arg.trim_matches('"').to_owned()).collect();
        let (name, action) = match verb {
            "show-hotkey-overlay" => ("단축키 안내".into(), Action::Panel(Msg::Guide)),
            "control" => ("제어센터".into(), Action::Panel(Msg::Control)),
            "ghostty" | "swaylock" => {
                let name = if verb == "ghostty" {
                    "터미널 열기"
                } else {
                    "화면 잠금"
                };
                (
                    name.into(),
                    Action::Shortcut(vec!["spawn".into(), "--".into(), verb.into()]),
                )
            }
            _ => {
                let Some(label) = action_label(verb) else {
                    continue;
                };
                let name = label.replace("{}", &args.join(" "));
                let mut action = vec![verb.to_owned()];
                if !args.is_empty() {
                    action.push("--".into());
                    action.extend(args);
                }
                (name, Action::Shortcut(action))
            }
        };
        let mut it = Entry::new(name, labels.join("  "), "input-keyboard", action);
        it.index(&command);
        list.push(it);
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

fn favorite_ids(value: &str) -> Option<Vec<String>> {
    let value = value.trim().trim_start_matches("@as ");
    if let Ok(ids) = serde_json::from_str(value) {
        return Some(ids);
    }
    let mut value = value.strip_prefix('[')?.strip_suffix(']')?.trim();
    let mut ids = Vec::new();
    while !value.is_empty() {
        let quote = value.chars().next()?;
        if !matches!(quote, '\'' | '"') {
            return None;
        }
        let mut chars = value[1..].chars();
        let mut id = String::new();
        loop {
            let c = chars.next()?;
            if c == quote {
                break;
            }
            id.push(if c == '\\' { chars.next()? } else { c });
        }
        ids.push(id);
        value = chars.as_str().trim_start();
        if !value.is_empty() {
            value = value.strip_prefix(',')?.trim_start();
        }
    }
    Some(ids)
}

fn read_favorites() -> Option<Vec<String>> {
    let output = Command::new("gsettings")
        .args(["get", SCHEMA, FAVORITES])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    favorite_ids(std::str::from_utf8(&output.stdout).ok()?)
}

fn write_favorites(ids: &[String]) -> bool {
    let value = serde_json::to_string(ids).expect("desktop IDs serialize as JSON strings");
    Command::new("gsettings")
        .args(["set", SCHEMA, FAVORITES, &value])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn reorder(ids: &mut Vec<String>, from: &str, to: &str) {
    let Some(i) = ids.iter().position(|v| v == from) else {
        return;
    };
    let Some(j) = ids.iter().position(|v| v == to) else {
        return;
    };
    let moved = ids.remove(i);
    ids.insert(j, moved);
}

fn window_id(windows: &serde_json::Value, aliases: &[String]) -> Option<u64> {
    let mut found: Vec<_> = windows
        .as_array()?
        .iter()
        .filter(|win| {
            win["app_id"]
                .as_str()
                .is_some_and(|id| aliases.iter().any(|a| a.eq_ignore_ascii_case(id)))
        })
        .collect();
    found.sort_by_key(|w| {
        let t = &w["focus_timestamp"];
        (
            t["secs"].as_u64().unwrap_or(0),
            t["nanos"].as_u64().unwrap_or(0),
        )
    });
    let latest = found.last()?;
    let target = if latest["is_focused"].as_bool() == Some(true) {
        found.first()?
    } else {
        latest
    };
    target["id"].as_u64()
}

fn terminal_input(command: &str) -> String {
    // Ghostty raw: interprets backslash escapes. Never send a newline or
    // control sequence, including a literal "\n" pasted by the user.
    let safe = command
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    format!(
        "--input=raw:{} ",
        safe.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

fn run(entry: Action, name: String, id: Option<String>) {
    let mut cmd = Command::new("niri");
    cmd.args(["msg", "action"]);
    match entry {
        Action::Panel(_) => return,
        Action::Shortcut(args) => {
            cmd.args(args);
        }
        Action::Terminal => {
            cmd.args(["spawn", "--", "ghostty", &terminal_input(&name)]);
        }
        Action::App {
            path,
            aliases,
            dbus,
        } => {
            let window = Command::new("niri")
                .args(["msg", "--json", "windows"])
                .output()
                .ok()
                .and_then(|output| serde_json::from_slice(&output.stdout).ok())
                .and_then(|windows| window_id(&windows, &aliases));
            if let Some(window) = window {
                cmd.args(["focus-window", "--id", &window.to_string()]);
            } else if let Some(bus) = id
                .as_deref()
                .and_then(|s| s.strip_suffix(".desktop"))
                .filter(|_| dbus)
            {
                cmd.args(["spawn", "--", "gapplication", "launch", bus]);
            } else {
                cmd.args(["spawn", "--", "gio", "launch"]).arg(path);
            }
        }
    }
    let _ = cmd.status();
}

pub struct Dock {
    items: Vec<Entry>,
    pins: Vec<String>,
    query: String,
    editing: bool,
    matches: Vec<usize>,
    direct: Option<Entry>,
    selected: usize,
    dragging: Option<usize>,
    hover: Option<usize>,
    error: bool,
}

impl Default for Dock {
    fn default() -> Self {
        Self::new()
    }
}

impl Dock {
    pub fn new() -> Self {
        Self {
            items: applications(),
            pins: read_favorites().unwrap_or_default(),
            query: String::new(),
            editing: false,
            matches: Vec::new(),
            direct: None,
            selected: 0,
            dragging: None,
            hover: None,
            error: false,
        }
    }

    fn open(&mut self, editing: bool) -> Task<Msg> {
        self.editing = editing;
        self.error = false;
        self.query.clear();
        self.dragging = None;
        self.hover = None;
        self.pins = read_favorites().unwrap_or_else(|| self.pins.clone());
        self.items = applications();
        if !editing {
            self.items.extend(shortcuts());
            self.items.extend(commands());
        }
        self.filter()
    }

    fn entry(&self, index: usize) -> Option<&Entry> {
        if index == self.items.len() {
            self.direct.as_ref()
        } else {
            self.items.get(index)
        }
    }

    fn filter(&mut self) -> Task<Msg> {
        self.selected = 0;
        self.direct = None;
        let query = self.query.trim();
        let terms = query
            .to_lowercase()
            .split_whitespace()
            .map(|word| (word.to_string(), keyboard_keys(word)))
            .collect::<Vec<_>>();
        let mut results = Vec::new();
        for (i, it) in self.items.iter().enumerate() {
            if self.editing && it.desktop_id.is_none() {
                continue;
            }
            if terms.is_empty() {
                if it.desktop_id.is_none() {
                    continue;
                }
                let order = it
                    .desktop_id
                    .as_ref()
                    .and_then(|id| self.pins.iter().position(|s| s == id))
                    .unwrap_or(self.pins.len());
                results.push((order, 0, i));
            } else if let Some(score) = it.score(&terms) {
                let rank = match it.kind() {
                    "앱" => 0,
                    "단축키" => 1,
                    _ => 2,
                };
                let cost = if it.name.eq_ignore_ascii_case(query) {
                    0
                } else {
                    score * 3 + rank + 1
                };
                results.push((cost, it.name.chars().count(), i));
            }
        }
        results.sort_unstable();
        self.matches = results
            .into_iter()
            .take(if self.editing || terms.is_empty() {
                usize::MAX
            } else {
                40
            })
            .map(|(_, _, i)| i)
            .collect();
        if !self.editing && !query.is_empty() {
            let command = terms.len() > 1
                && self
                    .items
                    .iter()
                    .any(|it| matches!(it.action, Action::Terminal) && it.name == terms[0].0);
            if command || self.matches.is_empty() {
                self.direct = Some(Entry::new(
                    query.into(),
                    "터미널에 입력 · Enter로 실행".into(),
                    "utilities-terminal",
                    Action::Terminal,
                ));
                self.matches.insert(
                    if command { 0 } else { self.matches.len() },
                    self.items.len(),
                );
            }
        }
        Task::batch([operation::focus(INPUT), self.scroll()])
    }

    fn scroll(&self) -> Task<Msg> {
        operation::scroll_to(
            RESULTS,
            operation::AbsoluteOffset {
                x: 0.0,
                y: self.selected.saturating_sub(4) as f32 * RESULT_HEIGHT,
            },
        )
    }

    fn is_pinned(&self, item: &Entry) -> bool {
        item.desktop_id
            .as_ref()
            .is_some_and(|id| self.pins.contains(id))
    }

    fn change_pins(&mut self, change: impl FnOnce(&mut Vec<String>)) {
        self.dragging = None;
        self.hover = None;
        let Some(mut pins) = read_favorites() else {
            self.error = true;
            return;
        };
        change(&mut pins);
        self.error = !write_favorites(&pins);
        if !self.error {
            self.pins = pins;
        }
    }

    fn activate(&mut self, index: usize, from_search: bool) -> Task<Msg> {
        let Some(item) = self.entry(index) else {
            return Task::none();
        };
        let id = item.desktop_id.clone();
        if from_search && self.editing {
            if let Some(id) = id {
                self.change_pins(|pins| {
                    if pins.contains(&id) {
                        pins.retain(|s| *s != id)
                    } else {
                        pins.push(id)
                    }
                });
            }
            return operation::focus(INPUT);
        }
        let action = item.action.clone();
        if let Action::Panel(message) = action {
            return Task::done(message);
        }
        let name = item.name.clone();
        let launch = Task::perform(
            async move {
                // Release exclusive keyboard focus before niri actions target a window.
                if from_search {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                let _ = tokio::task::spawn_blocking(move || run(action, name, id)).await;
            },
            |_| Msg::Done,
        );
        if from_search {
            Task::batch([Task::done(Msg::Close), launch])
        } else {
            launch
        }
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Add => return self.open(true),
            Msg::Search => return self.open(false),
            Msg::Query(value) => {
                self.query = value;
                return self.filter();
            }
            Msg::Up | Msg::Down if !self.matches.is_empty() => {
                let n = self.matches.len();
                self.selected = if matches!(msg, Msg::Down) {
                    (self.selected + 1) % n
                } else {
                    (self.selected + n - 1) % n
                };
                return self.scroll();
            }
            Msg::Submit => {
                if let Some(&index) = self.matches.get(self.selected) {
                    return self.activate(index, true);
                }
            }
            Msg::Choose(index) => return self.activate(index, true),
            Msg::Press(index) => self.dragging = Some(index),
            Msg::Hover(index) => self.hover = index,
            Msg::DropOutside => {
                self.dragging = None;
                self.hover = None;
            }
            Msg::Release(index) => {
                if let Some(from) = self.dragging.take() {
                    if from == index {
                        return self.activate(index, false);
                    }
                    let id = |n| {
                        self.items
                            .get(n)
                            .and_then(|it: &Entry| it.desktop_id.clone())
                    };
                    if let (Some(old), Some(new)) = (id(from), id(index)) {
                        self.change_pins(|pins| reorder(pins, &old, &new));
                    }
                }
            }
            Msg::RemoveDragged => {
                if let Some(index) = self.dragging.take() {
                    return self.update(Msg::Unpin(index));
                }
            }
            Msg::Unpin(index) => {
                if let Some(id) = self.items.get(index).and_then(|it| it.desktop_id.clone()) {
                    self.change_pins(|pins| pins.retain(|p| *p != id));
                }
            }
            _ => {}
        }
        Task::none()
    }

    pub fn view(&self, scale: f32) -> Element<'_, Msg> {
        let scale = scale.clamp(0.7, 1.6);
        responsive(move |size| self.bar(scale, size.width.min(860.0 * scale)))
            .height(52.0 * scale)
            .into()
    }

    fn bar(&self, scale: f32, width: f32) -> Element<'_, Msg> {
        let pins = self
            .pins
            .iter()
            .filter_map(|id| {
                self.items
                    .iter()
                    .position(|it| it.desktop_id.as_ref() == Some(id))
            })
            .collect::<Vec<_>>();
        let room = (width - 196.0 * scale).max(width * 0.56);
        let step = (room / pins.len().max(1) as f32).clamp(24.0 * scale, 41.0 * scale);
        let icon_size = (step - 6.0 * scale).min(30.0 * scale);
        let mut apps = Row::new().align_y(Alignment::Center);
        for &index in &pins {
            let item = &self.items[index];
            let hot = self.hover == Some(index);
            let active = self.dragging == Some(index);
            let tile = container(picture(item.icon.as_ref(), &item.name, icon_size))
                .center_x(step)
                .center_y(38.0 * scale)
                .style(move |theme| container::Style {
                    background: if active {
                        Some(theme.extended_palette().primary.weak.color.into())
                    } else if hot {
                        Some(theme.extended_palette().background.strong.color.into())
                    } else {
                        None
                    },
                    border: border::rounded(9),
                    ..Default::default()
                });
            apps = apps.push(
                mouse_area(tile)
                    .interaction(if self.dragging.is_some() {
                        mouse::Interaction::Grabbing
                    } else {
                        mouse::Interaction::Pointer
                    })
                    .on_press(Msg::Press(index))
                    .on_release(Msg::Release(index))
                    .on_right_press(Msg::Unpin(index))
                    .on_enter(Msg::Hover(Some(index))),
            );
        }
        let hint = if self.error {
            "독을 저장하지 못했습니다"
        } else if self.dragging.is_some() {
            "놓아서 이동 · − 로 제거"
        } else if let Some(it) = self.hover.and_then(|i| self.items.get(i)) {
            &it.name
        } else if width < 560.0 * scale {
            "⌘D"
        } else {
            "검색    ⌘D"
        };
        let search = button(
            row![
                symbol("system-search-symbolic", "⌕", 17.0 * scale),
                text(hint)
                    .size(15.0 * scale)
                    .wrapping(iced::widget::text::Wrapping::None)
            ]
            .spacing(8.0 * scale)
            .height(Fill)
            .align_y(Alignment::Center),
        )
        .padding([0.0, 11.0 * scale])
        .height(36.0 * scale)
        .width(Fill)
        .clip(true)
        .style(|theme, status| {
            let mut s = button::subtle(theme, status);
            s.border = border::rounded(9);
            if status == button::Status::Active {
                s.background = Some(theme.extended_palette().background.weak.color.into());
            }
            s
        })
        .on_press(Msg::Search);
        let keyboard = button(symbol("input-keyboard-symbolic", "⌨", 20.0 * scale))
            .padding(7.0 * scale)
            .style(button::text)
            .on_press(Msg::Guide);
        let end: Element<'_, Msg> = if self.dragging.is_some() {
            mouse_area(
                container(text("−").size(25.0 * scale))
                    .center(34.0 * scale)
                    .style(|theme: &Theme| container::Style {
                        text_color: Some(theme.palette().danger),
                        ..Default::default()
                    }),
            )
            .interaction(mouse::Interaction::Pointer)
            .on_release(Msg::RemoveDragged)
            .into()
        } else {
            button(symbol("list-add-symbolic", "+", 20.0 * scale))
                .padding(7.0 * scale)
                .style(button::text)
                .on_press(Msg::Add)
                .into()
        };
        let mut line = row![search, keyboard]
            .spacing(4.0 * scale)
            .align_y(Alignment::Center);
        if !pins.is_empty() {
            let total = step * pins.len() as f32;
            let pinned = mouse_area(apps).on_exit(Msg::Hover(None));
            if total > room {
                line = line.push(
                    scrollable(pinned)
                        .horizontal()
                        .width(room)
                        .height(39.0 * scale),
                );
            } else {
                line = line.push(pinned);
            }
        }
        line = line.push(end);
        mouse_area(
            container(line)
                .width(width)
                .center_y(52.0 * scale)
                .padding([0.0, 8.0 * scale])
                .style(panel),
        )
        .on_exit(Msg::DropOutside)
        .on_release(Msg::DropOutside)
        .into()
    }

    pub fn search_view(&self) -> Element<'_, Msg> {
        let placeholder = if self.editing {
            "독에 고정할 앱 검색"
        } else {
            "앱, 명령어, 단축키 검색"
        };
        let input = text_input(placeholder, &self.query)
            .id(INPUT)
            .padding(11)
            .size(17)
            .on_input(Msg::Query)
            .on_submit(Msg::Submit);
        let head = row![
            input,
            button(symbol("input-keyboard-symbolic", "⌨", 21.0))
                .on_press(Msg::Guide)
                .style(button::text),
            button(symbol("window-close-symbolic", "×", 18.0))
                .on_press(Msg::Close)
                .style(button::text)
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let mut list = Column::new().width(Fill);
        for (pos, &index) in self.matches.iter().enumerate() {
            let Some(item) = self.entry(index) else {
                continue;
            };
            let chosen = pos == self.selected;
            let label = if self.editing {
                if self.is_pinned(item) {
                    "✓  고정됨"
                } else {
                    "+  고정"
                }
            } else if item.detail.is_empty() {
                item.kind()
            } else {
                item.detail.as_str()
            };
            let line = row![
                picture(item.icon.as_ref(), &item.name, 27.0),
                text(&item.name)
                    .size(16)
                    .width(Fill)
                    .wrapping(iced::widget::text::Wrapping::None),
                text(label)
                    .size(13)
                    .wrapping(iced::widget::text::Wrapping::None)
            ]
            .height(Fill)
            .align_y(Alignment::Center)
            .spacing(12);
            list = list.push(
                button(line)
                    .on_press(Msg::Choose(index))
                    .height(RESULT_HEIGHT)
                    .width(Fill)
                    .padding([0, 12])
                    .clip(true)
                    .style(move |theme, status| {
                        let mut style = button::subtle(theme, status);
                        if chosen {
                            let pair = theme.extended_palette().primary.weak;
                            style.background = Some(pair.color.into());
                            style.text_color = pair.text;
                        }
                        style.border = border::rounded(9);
                        style
                    }),
            );
        }
        if self.matches.is_empty() {
            list = list.push(
                container(text("검색 결과가 없습니다"))
                    .center_x(Fill)
                    .center_y(120),
            );
        }
        let hint = if self.error {
            "독을 저장하지 못했습니다. GNOME 즐겨찾기 설정을 확인하세요."
        } else if self.editing {
            "앱을 눌러 고정하거나 해제하세요. 독에서 아이콘을 끌면 순서가 바뀝니다."
        } else {
            "↑ ↓  선택      Enter  열기      Esc  닫기"
        };
        container(
            column![
                head,
                scrollable(list).id(RESULTS).height(Fill),
                text(hint).size(13)
            ]
            .spacing(10),
        )
        .padding(15)
        .width(Fill)
        .height(Fill)
        .style(panel)
        .into()
    }
}

fn panel(theme: &Theme) -> container::Style {
    let colors = &theme.extended_palette().background;
    container::Style {
        background: Some(colors.base.color.into()),
        text_color: Some(colors.base.text),
        border: Border {
            radius: 14.0.into(),
            color: colors.strong.color,
            width: 1.5,
        },
        ..Default::default()
    }
}

fn picture(path: Option<&PathBuf>, name: &str, size: f32) -> Element<'static, Msg> {
    match path {
        Some(file) if file.extension().is_some_and(|s| s == "svg") => {
            svg(file.clone()).width(size).height(size).into()
        }
        Some(file) => image(file.clone()).width(size).height(size).into(),
        None => container(text(name.chars().next().unwrap_or('•').to_string()).size(size * 0.65))
            .center(size)
            .style(container::rounded_box)
            .into(),
    }
}

fn symbol(name: &str, fallback: &str, size: f32) -> Element<'static, Msg> {
    if let Some(icon) = icon_for(name) {
        return svg(icon)
            .width(size)
            .height(size)
            .style(|theme: &Theme, _| svg::Style {
                color: Some(theme.palette().text),
            })
            .into();
    }
    container(text(fallback.to_owned()).size(size))
        .center(size)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_app_labels_ignore_secondary_desktop_actions() {
        let entry=desktop_entry(PathBuf::from("app.desktop"),"google-chrome.desktop",
            "[Desktop Entry]\nType=Application\nName=Google Chrome\nName[ko]=구글 크롬\n[Desktop Action NewWindow]\nName[ko]=새 창\n").unwrap();
        assert_eq!(entry.name, "구글 크롬");
        assert_eq!(aliases_for("chrome-pwa-Default"), "");
        assert!(entry.score(&[("크롬".into(), "zmfha".into())]).is_some());
        assert!(entry.score(&[("zmfha".into(), "zmfha".into())]).is_some());
        assert!(
            desktop_entry(
                PathBuf::new(),
                "hidden.desktop",
                "[Desktop Entry]\nType=Application\nName=Hidden\nHidden=true"
            )
            .is_none()
        );
    }

    #[test]
    fn keyboard_layout_search() {
        assert_eq!(keyboard_keys("크롬"), "zmfha");
        assert_eq!(keyboard_keys("ㅗ새ㅔ"), "htop");
        assert_eq!(keyboard_keys("한글"), "gksrmf");
        assert_eq!(keyboard_keys("ㅎ"), "g");
        assert_eq!(key_label("Mod+Shift+F"), "⌘⇧F");
    }

    #[test]
    fn gsettings_roundtrip_and_reordering() {
        assert_eq!(favorite_ids("@as []"), Some(vec![]));
        let mut ids = favorite_ids(r#"['a.desktop', 'b.desktop', "c'd.desktop"]"#).unwrap();
        reorder(&mut ids, "a.desktop", "c'd.desktop");
        assert_eq!(ids, ["b.desktop", "c'd.desktop", "a.desktop"]);
        assert_eq!(
            favorite_ids(&serde_json::to_string(&ids).unwrap()),
            Some(ids)
        );
        assert_eq!(favorite_ids("['incomplete]"), None);
    }

    #[test]
    fn focuses_recent_window_then_cycles() {
        let mut windows = serde_json::json!([
            {"app_id":"demo","id":4,"focus_timestamp":{"secs":4}},
            {"app_id":"other","id":2,"focus_timestamp":{"secs":12}},
            {"app_id":"Demo","id":9,"focus_timestamp":{"secs":8}},
        ]);
        let aliases = ["demo".into()];
        assert_eq!(window_id(&windows, &aliases), Some(9));
        windows[2]["is_focused"] = true.into();
        assert_eq!(window_id(&windows, &aliases), Some(4));
        assert_eq!(window_id(&windows, &["missing".into()]), None);
    }

    #[test]
    fn terminal_input_never_includes_an_enter_key() {
        assert_eq!(terminal_input("ls -la"), "--input=raw:ls -la ");
        assert_eq!(
            terminal_input("echo \\n\n\r\u{1b}"),
            "--input=raw:echo \\\\n "
        );
    }
}
