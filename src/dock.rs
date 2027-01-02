//! The dock, the search panel above it and the chooser of docked apps.
//! The dock shows GNOME's favourites, so both desktops share one list.
use crate::ui::{self, Tone, g};
use iced::{
    Alignment::Center,
    Element, Event, Fill, Length, Point, Rectangle, Renderer, Size, Subscription, Task, Theme,
    Vector,
    advanced::{
        self, Clipboard, Layout, Renderer as _, Shell, Widget, layout, renderer,
        text::Paragraph as _,
        widget::{Tree, tree},
    },
    border,
    futures::{SinkExt, Stream},
    mouse,
    widget::{
        button, column, container, mouse_area, operation, row, scrollable, sensor, space, text,
        text_input,
    },
};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, LazyLock, Mutex, RwLock},
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, BufReader};

const INPUT: &str = "search-input";
const RESULTS: &str = "search-results";
const RESULT_HEIGHT: f32 = 46.;
const CELL_HEIGHT: f32 = 78.;
const COLUMNS: usize = 7;
const SCHEMA: &str = "org.gnome.shell";
const FAVORITES: &str = "favorite-apps";
const CONSOLE: &str = "\u{f018d}";
const MICROPHONE: &str = "\u{f036c}";

#[derive(Debug, Clone)]
pub enum Msg {
    // The desktop acts on these.
    Guide,
    Settings,
    Wallpaper,
    Control,
    Capture,
    Power,
    Close,
    Hint(String, Option<String>),
    // Search, or the chooser of docked apps.
    Search,
    Add,
    Query(String),
    /// Hangul that is still being composed.
    Preedit(String),
    Up,
    Down,
    Tab(bool),
    Submit,
    Choose(usize),
    Focus,
    // Docked apps and the running ones behind them, by their place.
    Open(usize),
    Drag(usize),
    Trash(bool),
    Drop(usize, usize),
    /// A running app was dragged to a place among the docked ones.
    Keep(usize, usize),
    /// The button went up where the dock could not see it.
    Cancel,
    /// The wheel was turned over more apps than fit.
    Roll(f32),
    Loaded(Catalog),
    Pins(Vec<String>),
    Saved(Option<Vec<String>>),
    Done,
}

// ---- entries --------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    App,
    Shortcut,
    Command,
    /// What was typed, as a line for the terminal.
    Typed,
}
impl Kind {
    /// Also the first half of the keys in the usage file.
    fn name(self) -> &'static str {
        match self {
            Kind::App => "앱",
            Kind::Shortcut => "단축키",
            Kind::Command => "명령어",
            Kind::Typed => "직접 입력",
        }
    }
}

#[derive(Debug, Clone)]
enum Look {
    Picture(Option<PathBuf>),
    Glyph(&'static str),
}

#[derive(Debug, Clone)]
struct App {
    path: PathBuf,
    /// Lower-cased names its windows may carry as app_id.
    aliases: Vec<String>,
    /// The program it starts, when that is not one of its names. Others may start the same.
    program: Option<String>,
    exec: Vec<String>,
    dbus: bool,
    terminal: bool,
}

#[derive(Debug, Clone)]
enum Action {
    App(App),
    /// One of our own panels, by its command name.
    Panel(&'static str),
    /// Arguments of `niri msg action`.
    Niri(Vec<String>),
    /// Put on the prompt of a terminal, never run.
    Type,
}

/// Lower-cased words to search in, and the keys that type them.
#[derive(Debug, Clone, Default)]
struct Hay {
    name: String,
    detail: String,
    extra: String,
    name_keys: String,
    detail_keys: String,
    extra_keys: String,
}

#[derive(Debug, Clone)]
struct Entry {
    kind: Kind,
    name: String,
    note: String,
    keys: Vec<String>,
    desktop_id: Option<String>,
    /// Hidden apps are not searchable, but may still be docked.
    shown: bool,
    look: Look,
    action: Action,
    hay: Hay,
}

/// How well the name of a program fits: worse than any name of the app itself.
const PROGRAM: usize = 9;

impl Entry {
    fn new(kind: Kind, name: String, note: String, look: Look, action: Action) -> Self {
        let mut entry = Self {
            kind,
            name,
            note,
            keys: vec![],
            desktop_id: None,
            shown: true,
            look,
            action,
            hay: Hay::default(),
        };
        let detail = entry.note.clone();
        entry.index(&detail, "");
        entry
    }

    fn index(&mut self, detail: &str, extra: &str) {
        let (name, detail) = (self.name.to_lowercase(), detail.to_lowercase());
        let extra = extra.to_lowercase();
        self.hay = Hay {
            name_keys: typed_keys(&name),
            detail_keys: typed_keys(&detail),
            extra_keys: typed_keys(&extra),
            name,
            detail,
            extra,
        };
    }

    fn ident(&self) -> String {
        format!("{}:{}", self.kind.name(), self.name)
    }

    /// How well the lower-cased name of a window fits this app. The best is 0.
    fn owns(&self, window: &str) -> Option<usize> {
        match &self.action {
            Action::App(app) => app
                .aliases
                .iter()
                .position(|alias| alias == window)
                .or_else(|| (app.program.as_deref() == Some(window)).then_some(PROGRAM)),
            Action::Panel(_) => {
                let id = self.desktop_id.as_deref()?;
                (id.strip_suffix(".desktop") == Some(window)).then_some(0)
            }
            _ => None,
        }
    }

    /// A program that is not among the installed apps, known only by its window.
    fn stranger(window: &str) -> Self {
        let app = App {
            path: PathBuf::new(),
            aliases: vec![window.to_lowercase()],
            program: None,
            exec: vec![],
            dbus: false,
            terminal: false,
        };
        Self::new(
            Kind::App,
            ui::short(window).to_owned(),
            String::new(),
            Look::Picture(icon_for(window)),
            Action::App(app),
        )
    }

    /// How badly a word fits, or nothing when it does not fit at all.
    fn score(&self, token: &str, typed: &str) -> Option<usize> {
        let hay = &self.hay;
        let n = typed.len();
        // One Latin letter under a Korean layout says nothing; one jamo is a start.
        let clear = n > 1 || !token.is_ascii();
        Some(match () {
            _ if hay.name == token => 0,
            _ if hay.name.starts_with(token) => 2,
            _ if at_word(&hay.name, token) => 3,
            _ if self.kind == Kind::App && hay.detail.starts_with(token) => 3,
            _ if self.kind == Kind::App && n > 2 && at_word(&hay.extra, token) => 3,
            _ if hay.name.contains(token) => 5,
            _ if at_word(&hay.detail, token) => 6,
            _ if clear && hay.name_keys == typed => 1,
            _ if clear && hay.name_keys.starts_with(typed) => 3,
            _ if clear && after_space(&hay.name_keys, typed) => 4,
            _ if n > 2 && hay.name_keys.contains(typed) => 6,
            // 전체화면 = 전체 화면
            _ if n > 4 && hay.name_keys.replace(' ', "").contains(typed) => 6,
            _ if n > 2 && after_space(&hay.detail_keys, typed) => 7,
            _ if hay.detail.contains(token) => 8,
            _ if at_word(&hay.extra, token) => 8,
            _ if n > 2 && after_space(&hay.extra_keys, typed) => 9,
            _ if self.kind.name().starts_with(token) => 9,
            _ => return None,
        })
    }

    fn fit(&self, tokens: &[(String, String)]) -> Option<usize> {
        tokens.iter().map(|(t, keys)| self.score(t, keys)).sum()
    }
}

fn at_word(hay: &str, word: &str) -> bool {
    hay.match_indices(word)
        .any(|(i, _)| !hay[..i].ends_with(char::is_alphanumeric))
}
fn after_space(hay: &str, word: &str) -> bool {
    hay.match_indices(word)
        .any(|(i, _)| i == 0 || hay[..i].ends_with(' '))
}

/// The two-set keys that type a text, so a forgotten 한/영 switch still finds it.
fn typed_keys(text: &str) -> String {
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

// ---- finding --------------------------------------------------------------------
type Used = HashMap<String, i64>;

fn tokens(query: &str) -> Vec<(String, String)> {
    query
        .to_lowercase()
        .split_whitespace()
        .map(|word| (word.to_owned(), typed_keys(word)))
        .collect()
}

/// Places of the fitting entries, best first. The place after the last entry stands
/// for the typed text itself: first when it begins with a command, otherwise last.
fn find(items: &[Entry], query: &str, used: &Used) -> Vec<usize> {
    let count = |it: &Entry| used.get(&it.ident()).copied().unwrap_or(0).max(0);
    let shown = || items.iter().enumerate().filter(|(_, it)| it.shown);
    let tokens = tokens(query);
    if tokens.is_empty() {
        let mut often = vec![];
        let mut rest = vec![];
        for (i, it) in shown() {
            match count(it) {
                0 if it.kind == Kind::Command => {}
                0 => rest.push(i),
                n => often.push((Reverse(n), i)),
            }
        }
        often.sort_unstable();
        return often.into_iter().map(|(_, i)| i).chain(rest).collect();
    }
    let mut hits: Vec<_> = shown()
        .filter_map(|(i, it)| {
            let cost = it.fit(&tokens)? as i64 * 2 + it.kind as i64 - count(it).min(3);
            Some((cost, it.name.chars().count(), i))
        })
        .collect();
    hits.sort_unstable();
    let mut hits: Vec<_> = hits.into_iter().take(40).map(|(_, _, i)| i).collect();
    let first = query.split_whitespace().next();
    let command = tokens.len() > 1
        && items
            .iter()
            .any(|it| it.kind == Kind::Command && Some(&*it.name) == first);
    hits.insert(if command { 0 } else { hits.len() }, items.len());
    hits
}

/// Every app that can be docked, in an order that stays put while pinning.
fn find_apps(items: &[Entry], query: &str) -> Vec<usize> {
    let tokens = tokens(query);
    let mut hits: Vec<_> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.shown && it.desktop_id.is_some())
        .filter_map(|(i, it)| Some((it.fit(&tokens)?, i)))
        .collect();
    hits.sort_unstable();
    hits.into_iter().map(|(_, i)| i).collect()
}

fn used_file() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".local/state/niri-search/used.json"))
}
fn read_used(file: &Path) -> Used {
    fs::read(file)
        .ok()
        .and_then(|s| serde_json::from_slice::<HashMap<String, serde_json::Value>>(&s).ok())
        .into_iter()
        .flatten()
        .filter_map(|(key, n)| Some((key, n.as_i64()?)))
        .collect()
}
fn write_used(file: &Path, used: &Used) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let new = file.with_extension("json.new");
    fs::write(&new, serde_json::to_vec(used)?)?;
    fs::rename(new, file)
}

// ---- icons ----------------------------------------------------------------------
pub fn data_dirs() -> Vec<PathBuf> {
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

/// Folders with icons, the chosen theme first.
fn icon_dirs() -> Vec<PathBuf> {
    let set = crate::ipc::run(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "icon-theme"],
    );
    let set = set.trim_matches('\'');
    let base = set.split('-').next().unwrap_or_default();
    let mut themes: Vec<&str> = vec![];
    for theme in [set, base, "Yaru", "hicolor", "Adwaita"] {
        if !theme.is_empty() && !themes.contains(&theme) {
            themes.push(theme);
        }
    }
    let data = data_dirs();
    let roots: Vec<_> = dirs::home_dir()
        .map(|home| home.join(".icons"))
        .into_iter()
        .chain(data.iter().map(|base| base.join("icons")))
        .filter(|dir| dir.is_dir())
        .collect();
    let mut found = vec![];
    for theme in themes {
        for root in &roots {
            for size in [
                "64x64", "48x48", "scalable", "128x128", "96x96", "256x256", "32x32", "512x512",
                "24x24", "16x16",
            ] {
                let dir = root.join(theme).join(size);
                found.push(dir.join("apps"));
                if matches!(size, "scalable" | "48x48") {
                    found.extend(
                        ["actions", "devices", "categories", "places", "mimetypes"]
                            .map(|group| dir.join(group)),
                    );
                }
            }
        }
    }
    found.extend(roots);
    found.extend(data.iter().map(|base| base.join("pixmaps")));
    found.retain(|dir| dir.is_dir());
    found
}

#[derive(Default)]
struct Icons {
    files: HashMap<String, PathBuf>,
    /// Which folders were read, and when they last changed.
    stamp: u64,
}
impl Icons {
    /// Read the folders again if an app was installed or the theme changed.
    fn refresh(&self) -> Option<Self> {
        let dirs = icon_dirs();
        let mut hash = DefaultHasher::new();
        for dir in &dirs {
            dir.hash(&mut hash);
            fs::metadata(dir)
                .and_then(|m| m.modified())
                .ok()
                .hash(&mut hash);
        }
        let stamp = hash.finish();
        if stamp == self.stamp {
            return None;
        }
        let mut files = HashMap::new();
        for file in dirs.iter().flat_map(fs::read_dir).flatten().flatten() {
            let path = file.path();
            if matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("svg" | "png" | "webp")
            ) && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                files.entry(stem.to_lowercase()).or_insert(path);
            }
        }
        Some(Self { files, stamp })
    }
}

static ICONS: LazyLock<RwLock<Icons>> =
    LazyLock::new(|| RwLock::new(Icons::default().refresh().unwrap_or_default()));
static APP_ICONS: LazyLock<RwLock<HashMap<String, PathBuf>>> = LazyLock::new(RwLock::default);

/// Resolve an app_id, startup class, desktop ID or themed icon name.
pub fn icon_for(app_id: &str) -> Option<PathBuf> {
    if app_id.starts_with('/') {
        let p = PathBuf::from(app_id);
        return p.is_file().then_some(p);
    }
    let key = app_id.trim_end_matches(".desktop").to_lowercase();
    if let Some(found) = APP_ICONS.read().ok()?.get(&key) {
        return Some(found.clone());
    }
    let icons = &ICONS.read().ok()?.files;
    icons
        .get(&key)
        .or_else(|| icons.get(key.rsplit('.').next()?))
        .cloned()
}

// ---- apps -----------------------------------------------------------------------
/// Ubuntu keeps translated app names in language packs, not in the desktop files.
#[derive(Default)]
struct Translations(HashMap<String, Vec<Vec<u8>>>);
impl Translations {
    fn get(&mut self, domain: &str, words: &str) -> Option<String> {
        if domain.is_empty() || domain.contains('/') || words.is_empty() {
            return None;
        }
        self.0
            .entry(domain.to_owned())
            .or_insert_with(|| {
                ["/usr/share/locale-langpack", "/usr/share/locale"]
                    .iter()
                    .filter_map(|base| fs::read(format!("{base}/ko/LC_MESSAGES/{domain}.mo")).ok())
                    .collect()
            })
            .iter()
            .find_map(|mo| message(mo, words).filter(|s| *s != words))
            .map(str::to_owned)
    }
}
/// Look a text up in a compiled gettext catalogue.
fn message<'a>(mo: &'a [u8], id: &str) -> Option<&'a str> {
    let number = |at: usize| {
        let bytes = mo.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
    };
    if number(0)? != 0x9504_12de {
        return None;
    }
    let (count, from, to) = (number(8)?, number(12)?, number(16)?);
    let string = |table: usize, i: usize| {
        let (size, at) = (number(table + i * 8)?, number(table + i * 8 + 4)?);
        mo.get(at..at.checked_add(size)?)
    };
    let i = (0..count).find(|&i| string(from, i) == Some(id.as_bytes()))?;
    std::str::from_utf8(string(to, i)?)
        .ok()
        .filter(|s| !s.is_empty())
}

/// What people call an app that has no Korean name, by a whole part of its desktop ID.
const NICKNAMES: [(&str, &str); 28] = [
    ("google-chrome", "크롬 구글 브라우저"),
    ("com.google.chrome", "크롬 구글 브라우저"),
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
    ("vim", "빔"),
    ("podbag", "팟백"),
    ("firecrab", "파이어크랩"),
    ("orca-ide", "오르카"),
    ("westerm", "웨스텀"),
    ("steam", "스팀"),
    ("spotify", "스포티파이"),
    ("slack", "슬랙"),
    ("zoom", "줌"),
    ("obs", "녹화 방송"),
    ("gimp", "김프"),
    ("code", "코드 편집기"),
    ("vscode", "코드 편집기 브이에스코드 비주얼 스튜디오"),
    ("niri-settings", "환경설정 독 크기"),
    ("niri-wallpaper", "배경화면 바탕화면 테마"),
];
fn nickname(id: &str) -> &'static str {
    let id = id.to_lowercase();
    let edge = |c: Option<char>| c.is_none_or(|c| matches!(c, '.' | '_' | '-'));
    NICKNAMES
        .iter()
        // Chrome's web apps have names of their own.
        .filter(|_| !id.starts_with("chrome-"))
        .find(|(part, _)| {
            id.match_indices(part).any(|(i, _)| {
                edge(id[..i].chars().next_back()) && edge(id[i + part.len()..].chars().next())
            })
        })
        .map_or("", |(_, words)| words)
}

/// Split a command line the way a shell does, without expanding anything.
fn split_words(line: &str) -> Vec<String> {
    let mut words = vec![];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None | Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
            (Some(_), _) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, _) if c.is_whitespace() => words.extend(word.take()),
            (None, _) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

fn installed(command: &str) -> bool {
    let runs = |file: &Path| {
        file.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if command.contains('/') {
        return runs(Path::new(command));
    }
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|dir| runs(&dir.join(command)))
}

/// `None` for anything that is not an app or cannot start here.
fn desktop_entry(
    path: PathBuf,
    id: &str,
    source: &str,
    translations: &mut Translations,
) -> Option<Entry> {
    let fields: HashMap<&str, &str> = source
        .lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1)
        .map(str::trim)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .map(|(key, value)| (key.trim_end(), value.trim_start()))
        .collect();
    let get = |key: &str| fields.get(key).copied().unwrap_or("");
    let exec = split_words(get("Exec"));
    let missing = |command: &str| !command.is_empty() && !installed(command);
    if get("Type") != "Application"
        || get("Hidden") == "true"
        || missing(get("TryExec"))
        || exec.first().is_some_and(|command| missing(command))
    {
        return None;
    }
    let here = |list: &str| list.split(';').any(|d| d.eq_ignore_ascii_case("niri"));
    let shown = get("NoDisplay") != "true"
        && (get("OnlyShowIn").is_empty() || here(get("OnlyShowIn")))
        && !here(get("NotShowIn"));

    let stem = id.trim_end_matches(".desktop");
    let domain = get("X-Ubuntu-Gettext-Domain");
    let mut korean = |field: &str| {
        ["[ko_KR]", "[ko]"]
            .iter()
            .map(|language| get(&format!("{field}{language}")))
            .find(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| translations.get(domain, get(field)))
    };
    let name = match stem {
        // Ours is called 설정 too.
        "org.gnome.Settings" => "그놈 설정".to_owned(),
        "niri-settings" => "설정".to_owned(),
        "niri-wallpaper" => "꾸미기".to_owned(),
        _ => korean("Name").unwrap_or_else(|| {
            match stem {
                "org.gnome.Nautilus" => "파일",
                "org.gnome.Calculator" => "계산기",
                "org.gnome.TextEditor" => "텍스트 편집기",
                "org.gnome.SystemMonitor" | "gnome-system-monitor" => "시스템 감시",
                "org.gnome.Calendar" => "달력",
                "org.gnome.clocks" => "시계",
                _ => get("Name"),
            }
            .to_owned()
        }),
    };
    if name.is_empty() {
        return None;
    }
    let generic = korean("GenericName").unwrap_or_default();
    let wrapper = |command: &str| {
        matches!(
            command,
            "env" | "sh" | "bash" | "flatpak" | "snap" | "python3" | "gtk-launch"
        )
    };
    let aliases: Vec<_> = [stem, get("StartupWMClass")]
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let program = exec
        .first()
        .filter(|_| !stem.starts_with("chrome-"))
        .and_then(|command| Path::new(command).file_name()?.to_str())
        .filter(|command| !wrapper(command))
        .map(str::to_lowercase)
        .filter(|command| !aliases.contains(command));
    let icon = icon_for(get("Icon")).or_else(|| icon_for(stem));
    if let Some(file) = &icon
        && let Ok(mut map) = APP_ICONS.write()
    {
        for alias in &aliases {
            map.insert(alias.clone(), file.clone());
        }
        if let Some(program) = &program {
            map.entry(program.clone()).or_insert_with(|| file.clone());
        }
    }
    let mut detail: Vec<&str> = vec![];
    for words in [get("Name"), &generic, get("GenericName"), nickname(stem)] {
        if !words.is_empty() && !words.eq_ignore_ascii_case(&name) && !detail.contains(&words) {
            detail.push(words);
        }
    }
    let detail = detail.join(", ");
    let extra = [stem, get("Keywords[ko]"), get("Keywords")]
        .join(" ")
        .replace(';', " ");
    let action = match stem {
        "niri-settings" => Action::Panel("settings"),
        "niri-wallpaper" => Action::Panel("wallpaper"),
        "niri-control" => Action::Panel("control"),
        "niri-hotkeys" => Action::Panel("guide"),
        _ => Action::App(App {
            path,
            aliases,
            program,
            exec,
            dbus: get("DBusActivatable") == "true",
            terminal: get("Terminal") == "true",
        }),
    };
    let own = matches!(action, Action::Panel(_));
    let note = if own || generic == name {
        String::new()
    } else {
        generic.clone()
    };
    let mut entry = Entry::new(Kind::App, name, note, Look::Picture(icon), action);
    entry.desktop_id = Some(id.to_owned());
    entry.shown = shown;
    entry.index(&detail, &extra);
    Some(entry)
}

/// Where an app's file is now. The copies that browser.rs makes in the user's folder come and
/// go with the colour mode, while the list of apps stays.
fn current(path: &Path) -> PathBuf {
    let roots = data_dirs().into_iter().map(|dir| dir.join("applications"));
    let roots: Vec<PathBuf> = roots.collect();
    roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok())
        .and_then(|rest| {
            roots
                .iter()
                .map(|root| root.join(rest))
                .find(|p| p.exists())
        })
        .unwrap_or_else(|| path.to_owned())
}
/// `applications/kde/foo.desktop` has the ID `kde-foo.desktop`.
fn desktop_files(dir: &Path, prefix: &str, found: &mut Vec<(String, PathBuf)>) {
    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = file.file_name().into_string() else {
            continue;
        };
        if file.file_type().is_ok_and(|kind| kind.is_dir()) {
            desktop_files(&file.path(), &format!("{prefix}{name}-"), found);
        } else if name.ends_with(".desktop") {
            found.push((format!("{prefix}{name}"), file.path()));
        }
    }
}

fn applications(pins: &[String]) -> Vec<Entry> {
    let mut translations = Translations::default();
    let mut seen = HashSet::new();
    let mut items = vec![];
    for root in data_dirs() {
        let mut files = vec![];
        desktop_files(&root.join("applications"), "", &mut files);
        for (id, path) in files {
            if seen.insert(id.clone())
                && let Ok(source) = fs::read_to_string(&path)
                && let Some(app) = desktop_entry(path, &id, &source, &mut translations)
            {
                items.push(app);
            }
        }
    }
    items.sort_by_cached_key(|it| {
        let id = it.desktop_id.clone().unwrap_or_default();
        let dotted = id.trim_end_matches(".desktop").contains('.');
        (it.name.to_lowercase(), !pins.contains(&id), dotted, id)
    });
    hide_twins(&mut items);
    items
}
/// Chrome registers itself twice.
fn hide_twins(items: &mut [Entry]) {
    let mut seen = HashSet::new();
    for it in items.iter_mut().filter(|it| it.shown) {
        if let Action::App(app) = &it.action {
            it.shown = seen.insert((it.name.clone(), app.exec.clone()));
        }
    }
}

/// Our own panels: desktop ID, command, name, icon name or glyph, other words.
const PANELS: [[&str; 5]; 6] = [
    [
        "niri-settings.desktop",
        "settings",
        "설정",
        "preferences-system",
        "settings 환경설정 화면 배율 독 크기 마우스 키보드",
    ],
    [
        "niri-wallpaper.desktop",
        "wallpaper",
        "꾸미기",
        "preferences-desktop-wallpaper",
        "wallpaper theme 배경화면 바탕화면 테마 색상",
    ],
    [
        "niri-control.desktop",
        "control",
        "제어센터",
        "\u{f062e}",
        "control center 빠른 설정 와이파이 블루투스 소리 밝기",
    ],
    [
        "",
        "capture",
        "화면 캡처",
        g::CAMERA,
        "screenshot capture 스크린샷 사진 찍기",
    ],
    [
        "",
        "power",
        "전원",
        g::POWER,
        "power off reboot sleep 끄기 종료 다시 시작 재부팅 절전 로그아웃",
    ],
    [
        "niri-hotkeys.desktop",
        "guide",
        "단축키 안내",
        g::KEYBOARD,
        "shortcuts keyboard help 키보드 도움말",
    ],
];
fn panels(apps: &[Entry]) -> Vec<Entry> {
    PANELS
        .into_iter()
        .filter(|[id, ..]| !apps.iter().any(|it| it.desktop_id.as_deref() == Some(*id)))
        .map(|[id, command, name, icon, words]| {
            let own = !icon.is_ascii();
            let look = if own {
                Look::Glyph(icon)
            } else {
                Look::Picture(icon_for(icon))
            };
            let mut it = Entry::new(
                Kind::App,
                name.into(),
                String::new(),
                look,
                Action::Panel(command),
            );
            it.index(words, "");
            it.desktop_id = (!own).then(|| id.to_owned());
            it
        })
        .collect()
}
fn panel(command: &str) -> Msg {
    match command {
        "settings" => Msg::Settings,
        "wallpaper" => Msg::Wallpaper,
        "control" => Msg::Control,
        "capture" => Msg::Capture,
        "power" => Msg::Power,
        _ => Msg::Guide,
    }
}

// ---- commands -------------------------------------------------------------------
/// One line about each command, from its manual.
fn whatis() -> HashMap<String, String> {
    let about = crate::ipc::run("timeout", &["3", "whatis", "-l", "-s", "1,8", "-w", "*"]);
    let mut found = HashMap::new();
    for line in about.lines() {
        if let Some((head, words)) = line.split_once(" - ")
            && let Some((name, section)) = head.trim_end().split_once(" (")
            && section.ends_with(')')
        {
            found
                .entry(name.to_owned())
                .or_insert_with(|| words.trim().to_owned());
        }
    }
    found
}

fn commands() -> Vec<Entry> {
    let mut about = whatis();
    let home = dirs::home_dir().unwrap_or_default();
    let mut dirs: Vec<_> = [".local/bin", ".cargo/bin", ".atuin/bin"]
        .iter()
        .map(|dir| home.join(dir))
        .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default()))
        .filter(|dir| dir.is_absolute())
        .collect();
    let mut seen = HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    let mut names = HashSet::new();
    for file in dirs.iter().flat_map(fs::read_dir).flatten().flatten() {
        let Ok(name) = file.file_name().into_string() else {
            continue;
        };
        let plain = name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b));
        let old = [".old", ".previous", ".bak"]
            .iter()
            .any(|end| name.ends_with(end));
        if plain
            && !old
            && !names.contains(&name)
            && file
                .path()
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            names.insert(name);
        }
    }
    let mut names: Vec<_> = names
        .into_iter()
        .map(|name| (about.remove(&name).unwrap_or_default(), name))
        .collect();
    names.sort_by_cached_key(|(words, name)| (words.is_empty(), name.to_lowercase()));
    names
        .into_iter()
        .map(|(words, name)| {
            Entry::new(
                Kind::Command,
                name,
                words,
                Look::Glyph(CONSOLE),
                Action::Type,
            )
        })
        .collect()
}

// ---- shortcuts ------------------------------------------------------------------
enum Token {
    Word(String),
    /// A quoted word is never a property.
    Quoted(String),
    Open,
    Close,
    End,
    /// `/-` comments out what follows it.
    Skip,
}
/// As much of the KDL grammar as niri's settings use.
fn kdl_tokens(text: &str) -> Vec<Token> {
    /// Read a string whose opening quote comes at `at`, after its hashes.
    fn string(text: &[char], at: &mut usize, hashes: usize, raw: bool) -> String {
        let mut out = String::new();
        *at += 1;
        while let Some(&c) = text.get(*at) {
            *at += 1;
            if c == '"'
                && text
                    .get(*at..*at + hashes)
                    .is_some_and(|end| end.iter().all(|c| *c == '#'))
            {
                *at += hashes;
                break;
            }
            if c == '\\' && !raw {
                match text.get(*at) {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(c) => out.push(*c),
                    None => break,
                }
                *at += 1;
            } else {
                out.push(c);
            }
        }
        out
    }
    /// Hashes before the quote of a raw string that starts at `at`, and where the quote is.
    fn raw(text: &[char], at: usize) -> Option<(usize, usize)> {
        let start = at + usize::from(text.get(at) == Some(&'r'));
        let hashes = text[start..].iter().take_while(|c| **c == '#').count();
        (start + hashes > at && text.get(start + hashes) == Some(&'"'))
            .then_some((hashes, start + hashes))
    }
    let text: Vec<char> = text.chars().collect();
    let mut found = vec![];
    let mut at = 0;
    while let Some(&c) = text.get(at) {
        match (c, text.get(at + 1)) {
            ('/', Some('/')) => {
                while text.get(at).is_some_and(|c| *c != '\n') {
                    at += 1;
                }
                continue;
            }
            ('/', Some('*')) => {
                while at < text.len() && !text[at..].starts_with(&['*', '/']) {
                    at += 1;
                }
                at += 2;
                continue;
            }
            ('/', Some('-')) => {
                found.push(Token::Skip);
                at += 2;
                continue;
            }
            ('{', _) => found.push(Token::Open),
            ('}', _) => found.push(Token::Close),
            ('\n' | ';', _) => found.push(Token::End),
            // The line goes on.
            ('\\', _) => {
                while text.get(at).is_some_and(|c| *c != '\n') {
                    at += 1;
                }
            }
            _ if c.is_whitespace() => {}
            _ => {
                let mut word = String::new();
                let mut quoted = false;
                while let Some(&c) = text.get(at) {
                    let fresh = word.is_empty() || word.ends_with('=');
                    if c == '"' {
                        quoted |= word.is_empty();
                        word += &string(&text, &mut at, 0, false);
                    } else if let Some((hashes, quote)) = raw(&text, at).filter(|_| fresh) {
                        quoted |= word.is_empty();
                        at = quote;
                        word += &string(&text, &mut at, hashes, true);
                    } else if c.is_whitespace() || matches!(c, '{' | '}' | ';') {
                        break;
                    } else {
                        word.push(c);
                        at += 1;
                    }
                    if quoted {
                        break;
                    }
                }
                found.push(if quoted {
                    Token::Quoted(word)
                } else {
                    Token::Word(word)
                });
                continue;
            }
        }
        at += 1;
    }
    found
}

#[derive(Default)]
struct Node {
    /// The name, then the arguments.
    words: Vec<String>,
    title: Option<String>,
    children: Vec<Node>,
}
fn kdl_nodes(tokens: &mut impl Iterator<Item = Token>) -> Vec<Node> {
    let mut list = vec![];
    let mut node = Node::default();
    let (mut skip_node, mut skip_next) = (false, false);
    while let Some(token) = tokens.next() {
        match token {
            Token::Skip if node.words.is_empty() => skip_node = true,
            Token::Skip => skip_next = true,
            Token::Open => {
                let children = kdl_nodes(tokens);
                if !std::mem::take(&mut skip_next) {
                    node.children = children;
                }
            }
            Token::End | Token::Close => {
                let node = std::mem::take(&mut node);
                if !node.words.is_empty() && !std::mem::take(&mut skip_node) {
                    list.push(node);
                }
                if matches!(token, Token::Close) {
                    return list;
                }
            }
            _ if std::mem::take(&mut skip_next) => {}
            Token::Quoted(word) => node.words.push(word),
            Token::Word(word) => match word.split_once('=') {
                Some((key, value)) if !node.words.is_empty() => {
                    if key == "hotkey-overlay-title" && value != "null" {
                        node.title = Some(value.to_owned());
                    }
                }
                _ => node.words.push(word),
            },
        }
    }
    if !node.words.is_empty() && !skip_node {
        list.push(node);
    }
    list
}

/// "⌘ ⇧ C"
fn key_caps(key: &str) -> String {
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
            "Print" => "PrtSc",
            "Delete" => "Del",
            _ => k,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn action_label(action: &str) -> Option<&'static str> {
    Some(match action {
        "show-hotkey-overlay" => "기본 단축키 목록",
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
fn action_glyph(action: &str) -> &'static str {
    let any = |parts: &[&str]| parts.iter().any(|part| action.contains(part));
    if any(&["screenshot"]) {
        g::CAMERA
    } else if any(&["monitor", "cast"]) {
        g::MONITOR
    } else if any(&["hotkey", "shortcuts"]) {
        g::KEYBOARD
    } else if any(&["touchpad"]) {
        g::MOUSE
    } else if action == "quit" {
        g::LOGOUT
    } else {
        g::WINDOWS
    }
}
/// What a command behind a key does, by a part of it.
const SPAWNS: [(&str, &str, &str); 14] = [
    ("@DEFAULT_AUDIO_SINK@ 0.1+", "소리 키우기", "\u{f057e}"),
    ("@DEFAULT_AUDIO_SINK@ 0.1-", "소리 줄이기", "\u{f0580}"),
    (
        "set-mute @DEFAULT_AUDIO_SINK@",
        "소리 끄기/켜기",
        "\u{f075f}",
    ),
    (
        "set-mute @DEFAULT_AUDIO_SOURCE@",
        "마이크 끄기/켜기",
        MICROPHONE,
    ),
    ("playerctl play-pause", "재생/일시정지", g::PLAY),
    ("playerctl stop", "재생 멈춤", "\u{f04db}"),
    ("playerctl previous", "이전 곡", g::PREVIOUS),
    ("playerctl next", "다음 곡", g::NEXT),
    ("set +10%", "화면 밝게", g::SUN),
    ("brightness-up", "화면 밝게", g::SUN),
    ("brightness-down", "화면 어둡게", "\u{f00de}"),
    ("set 10%-", "화면 어둡게", "\u{f00de}"),
    ("ghostty", "터미널 열기", CONSOLE),
    ("swaylock", "화면 잠금", g::LOCK),
];

/// Keys of our own panels by command, and everything else the keys of this session do.
fn shortcuts(kdl: &[String]) -> (HashMap<String, Vec<String>>, Vec<Entry>) {
    let mut panels: HashMap<String, Vec<String>> = HashMap::new();
    let mut found: Vec<(Vec<String>, String, &str, Vec<String>)> = vec![];
    for bind in kdl
        .iter()
        .flat_map(|text| kdl_nodes(&mut kdl_tokens(text).into_iter()))
        .filter(|node| node.words[0] == "binds")
        .flat_map(|node| node.children)
    {
        let key = &bind.words[0];
        if key.contains("Scroll") {
            continue;
        }
        let caps = (!key.starts_with("XF86")).then(|| key_caps(key));
        let add = |keys: &mut Vec<String>| {
            keys.extend(caps.clone().filter(|caps| !keys.contains(caps)));
        };
        for action in bind
            .children
            .iter()
            .flat_map(|node| match node.words[0].as_str() {
                "press" | "release" => node.children.iter().collect(),
                _ => vec![node],
            })
        {
            let (verb, args) = (&action.words[0], &action.words[1..]);
            let joined = args.join(" ");
            let spawned = verb.starts_with("spawn");
            // Our other commands, such as the lock, are listed by what they do.
            let panel = joined
                .rsplit_once("niri-desktop")
                .map(|(_, command)| command.trim_matches(|c: char| c == '"' || c.is_whitespace()))
                .filter(|c| *c == "search" || PANELS.iter().any(|[_, command, ..]| command == c));
            if spawned && let Some(command) = panel {
                add(panels.entry(command.to_owned()).or_default());
                continue;
            }
            let (label, glyph) = if spawned {
                let known = SPAWNS.iter().find(|(part, ..)| joined.contains(part));
                match (known, &bind.title) {
                    (Some((_, label, glyph)), _) => ((*label).to_owned(), *glyph),
                    (None, Some(title)) => (
                        title.split("  [").next().unwrap_or(title).to_owned(),
                        g::KEYBOARD,
                    ),
                    _ => continue,
                }
            } else {
                (
                    action_label(verb).unwrap_or(verb).replace("{}", &joined),
                    action_glyph(verb),
                )
            };
            let mut call = vec![verb.clone()];
            if !args.is_empty() {
                call.push("--".into());
                call.extend_from_slice(args);
            }
            match found.iter_mut().find(|(old, ..)| *old == call) {
                Some((.., keys)) => add(keys),
                None => {
                    let mut keys = vec![];
                    add(&mut keys);
                    found.push((call, label, glyph, keys));
                }
            }
        }
    }
    let entries = found
        .into_iter()
        .map(|(call, label, glyph, mut keys)| {
            keys.truncate(3);
            let words = format!("{} {}", call.join(" "), keys.join(" "));
            let mut it = Entry::new(
                Kind::Shortcut,
                label,
                String::new(),
                Look::Glyph(glyph),
                Action::Niri(call),
            );
            it.keys = keys;
            it.index("", &words);
            it
        })
        .collect();
    (panels, entries)
}

fn read_shortcuts() -> (HashMap<String, Vec<String>>, Vec<Entry>) {
    let dir = dirs::config_dir().unwrap_or_default().join("niri");
    let files = ["config.kdl", "native.kdl", "hotkeys-ko.kdl"]
        .map(|file| fs::read_to_string(dir.join(file)).unwrap_or_default());
    shortcuts(&files)
}

// ---- catalogue ------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct Catalog {
    items: Arc<Vec<Entry>>,
    pins: Option<Vec<String>>,
}
impl Catalog {
    /// Apps, panels and shortcuts. Commands take longer and only search needs them.
    fn read(with_commands: bool) -> Self {
        if let Some(fresh) = ICONS.read().ok().and_then(|icons| icons.refresh())
            && let Ok(mut icons) = ICONS.write()
        {
            *icons = fresh;
        }
        let pins = read_favorites();
        let mut items = applications(pins.as_deref().unwrap_or_default());
        items.extend(panels(&items));
        let (mut keys, shortcuts) = read_shortcuts();
        for it in &mut items {
            if let Action::Panel(command) = it.action {
                it.keys = keys.remove(command).unwrap_or_default();
            }
        }
        items.extend(shortcuts);
        if with_commands {
            items.extend(commands());
        }
        Self {
            items: Arc::new(items),
            pins,
        }
    }
}

/// What search offers, printed for checking: `--list`, or `--find` and some words.
pub fn print(words: Option<&str>) {
    let items = Catalog::read(true).items;
    let all = (0..items.len()).filter(|&i| items[i].shown).collect();
    for i in words.map_or(all, |words| find(&items, words, &Used::default())) {
        match items.get(i) {
            Some(it) => {
                let note = if it.keys.is_empty() {
                    &it.note
                } else {
                    &it.keys.join(", ")
                };
                println!("{} | {} | {note}", it.kind.name(), it.name);
            }
            None => println!("{} | {} |", Kind::Typed.name(), words.unwrap_or_default()),
        }
    }
}

// ---- docked apps ----------------------------------------------------------------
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

#[derive(Debug, Clone)]
enum Change {
    /// A new app, in front of another one or at the end.
    Add(String, Option<String>),
    Remove(String),
    /// The docked apps of this session in their new order.
    Order(Vec<String>),
}
impl Change {
    fn apply(&self, pins: &mut Vec<String>) {
        match self {
            Change::Add(id, next) if !pins.contains(id) => {
                let place = pins.iter().position(|pin| Some(pin) == next.as_ref());
                pins.insert(place.unwrap_or(pins.len()), id.clone());
            }
            Change::Add(..) => {}
            Change::Remove(id) => pins.retain(|pin| pin != id),
            Change::Order(order) => {
                // Apps that only the other desktop has keep their places.
                let mut next = order.iter().filter(|id| pins.contains(id));
                let moved = pins
                    .iter()
                    .map(|id| match order.contains(id) {
                        true => next.next().unwrap_or(id).clone(),
                        false => id.clone(),
                    })
                    .collect();
                *pins = moved;
            }
        }
        let mut seen = HashSet::new();
        pins.retain(|id| seen.insert(id.clone()));
    }
    /// GNOME may have changed the list meanwhile, so change what is there now.
    fn save(&self) -> Option<Vec<String>> {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock();
        let before = read_favorites()?;
        let mut pins = before.clone();
        self.apply(&mut pins);
        (pins == before || write_favorites(&pins)).then_some(pins)
    }
}

/// Apps docked or removed by GNOME, or by the other session.
pub fn subscription() -> Subscription<Msg> {
    fn follow() -> impl Stream<Item = Msg> {
        iced::stream::channel(4, async move |mut out| {
            let Ok(mut child) = crate::ipc::watcher("gsettings", &["monitor", SCHEMA, FAVORITES])
            else {
                return;
            };
            let Some(pipe) = child.stdout.take() else {
                return;
            };
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(ids) = line.split_once(": ").and_then(|(_, v)| favorite_ids(v))
                    && out.send(Msg::Pins(ids)).await.is_err()
                {
                    break;
                }
            }
        })
    }
    Subscription::run(follow)
}

// ---- starting things ------------------------------------------------------------
fn window_id(windows: &serde_json::Value, aliases: &[String]) -> Option<u64> {
    let mut found: Vec<_> = windows
        .as_array()?
        .iter()
        .filter(|win| {
            win["app_id"].as_str().is_some_and(|id| {
                let known = crate::ipc::canonical(id);
                aliases
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(id) || a.eq_ignore_ascii_case(known))
            })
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

/// A terminal with the command on its prompt. Only Enter runs it.
fn prompt(command: &str, zsh: Option<&Path>) -> Vec<String> {
    let safe: String = command.chars().filter(|c| !c.is_control()).collect();
    if let Some(dir) = zsh {
        return vec![
            "ghostty".into(),
            "-e".into(),
            "env".into(),
            format!("ZDOTDIR={}", dir.display()),
            format!("NIRI_SEARCH_COMMAND={safe}"),
            "zsh".into(),
            "-i".into(),
        ];
    }
    // Ghostty reads backslash escapes here. Without the filter above, a pasted
    // line break would run the command.
    let typed = safe.replace('\\', "\\\\").replace('"', "\\\"");
    vec!["ghostty".into(), format!("--input=raw:{typed} ")]
}
/// zsh can put text on its own prompt, which shows it once. Other shells get it as typing.
fn zsh_startup() -> io::Result<PathBuf> {
    if !env::var("SHELL").is_ok_and(|shell| shell.ends_with("/zsh")) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let dir = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or(io::ErrorKind::NotFound)?)
        .join("niri-desktop-zsh");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    fs::write(
        dir.join(".zshenv"),
        "[[ -r $HOME/.zshenv ]] && source $HOME/.zshenv\n",
    )?;
    fs::write(
        dir.join(".zshrc"),
        r#"ZDOTDIR=$HOME
[[ -r $HOME/.zshrc ]] && source $HOME/.zshrc
print -rz -- "$NIRI_SEARCH_COMMAND "
unset NIRI_SEARCH_COMMAND
# Lets Ghostty know when the shell is idle; otherwise it asks before closing.
[[ -n $GHOSTTY_RESOURCES_DIR && -r $GHOSTTY_RESOURCES_DIR/shell-integration/zsh/ghostty-integration ]] && source $GHOSTTY_RESOURCES_DIR/shell-integration/zsh/ghostty-integration
"#,
    )?;
    Ok(dir)
}

impl Entry {
    /// Arguments for `niri msg action`.
    fn call(&self) -> Vec<String> {
        let start = match &self.action {
            Action::Panel(_) => return vec![],
            Action::Niri(args) => return args.clone(),
            Action::Type => prompt(&self.name, zsh_startup().ok().as_deref()),
            // Its window is gone, and nobody knows how to start it again.
            Action::App(app) if app.path.as_os_str().is_empty() => return vec![],
            Action::App(app) if app.terminal => {
                // %f and its kind stand for files, and there are none.
                let code = |word: &String| word.len() == 2 && word.starts_with('%');
                ["ghostty", "-e"]
                    .map(String::from)
                    .into_iter()
                    .chain(app.exec.iter().filter(|word| !code(word)).cloned())
                    .collect()
            }
            Action::App(app) => match self.desktop_id.as_deref() {
                // "gio launch" quits before a cold D-Bus app has got the message.
                Some(id) if app.dbus => vec![
                    "gapplication".into(),
                    "launch".into(),
                    id.trim_end_matches(".desktop").into(),
                ],
                _ => vec![
                    "gio".into(),
                    "launch".into(),
                    current(&app.path).display().to_string(),
                ],
            },
        };
        ["spawn", "--"]
            .map(String::from)
            .into_iter()
            .chain(start)
            .collect()
    }
    /// The dock goes to an open window first; search always starts anew.
    fn run(&self, reuse: bool) {
        let window = match &self.action {
            Action::App(app) if reuse => {
                let list = crate::ipc::run("niri", &["msg", "--json", "windows"]);
                serde_json::from_str(&list)
                    .ok()
                    .and_then(|list| window_id(&list, &app.aliases))
            }
            _ => None,
        };
        let call = match window {
            Some(id) => vec!["focus-window".into(), "--id".into(), id.to_string()],
            None => self.call(),
        };
        if call.is_empty() {
            return;
        }
        let _ = Command::new("niri")
            .args(["msg", "action"])
            .args(call)
            .status();
    }
}

// ---- state ----------------------------------------------------------------------
/// A result as it is drawn: its words already cut to their room.
struct Line {
    index: usize,
    name: String,
    note: String,
}

pub struct Dock {
    items: Arc<Vec<Entry>>,
    pins: Vec<String>,
    /// Places in `items` of the docked apps that exist here.
    docked: Vec<usize>,
    /// Programs that have a window, in the order they came.
    open: Vec<String>,
    /// Those of them that are not docked. They stand behind a line.
    guests: Vec<Entry>,
    show_guests: bool,
    /// Without GNOME's settings there is no list to add to.
    can_pin: bool,
    used: Used,
    query: String,
    preedit: String,
    shown: bool,
    editing: bool,
    lines: Vec<Line>,
    /// The typed text as an entry after the last one in `items`.
    typed: Option<Entry>,
    selected: usize,
    /// The selection was moved with the keyboard.
    steered: bool,
    dragging: bool,
    /// The dragged app is a docked one, which can be thrown away.
    loose: bool,
    over_trash: bool,
    /// When a click last docked or removed an app.
    changed: Option<Instant>,
    saving: usize,
    loading: bool,
    error: bool,
}

impl Default for Dock {
    fn default() -> Self {
        Self::new()
    }
}

impl Dock {
    pub fn new() -> Self {
        let Catalog { items, pins } = Catalog::read(false);
        Self::with(items, pins)
    }

    fn with(items: Arc<Vec<Entry>>, pins: Option<Vec<String>>) -> Self {
        let mut dock = Self {
            items,
            can_pin: pins.is_some(),
            pins: pins.unwrap_or_default(),
            docked: vec![],
            open: vec![],
            guests: vec![],
            show_guests: true,
            used: Used::default(),
            query: String::new(),
            preedit: String::new(),
            shown: false,
            editing: false,
            lines: vec![],
            typed: None,
            selected: 0,
            steered: false,
            dragging: false,
            loose: false,
            over_trash: false,
            changed: None,
            saving: 0,
            loading: false,
            error: false,
        };
        dock.place();
        dock
    }

    /// Choosing docked apps, which takes clicks outside the panel too.
    pub fn editing(&self) -> bool {
        self.editing
    }

    fn open(&mut self, editing: bool) -> Task<Msg> {
        self.closed();
        self.shown = true;
        self.editing = editing;
        self.error = false;
        if let Some(file) = used_file() {
            self.used = read_used(&file);
        }
        // The last list serves until the new one is there.
        Task::batch([self.refresh(), self.load(), operation::focus(INPUT)])
    }

    /// The panel is gone.
    pub fn closed(&mut self) {
        self.shown = false;
        self.editing = false;
        self.query.clear();
        self.preedit.clear();
        self.lines.clear();
        self.typed = None;
        self.selected = 0;
        self.steered = false;
    }

    /// Read apps, icons and commands again in the background.
    pub fn load(&mut self) -> Task<Msg> {
        if std::mem::replace(&mut self.loading, true) {
            return Task::none();
        }
        background(
            || Catalog::read(true),
            |found| found.map_or(Msg::Done, Msg::Loaded),
        )
    }

    fn place(&mut self) {
        let places: HashMap<&str, usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| Some((it.desktop_id.as_deref()?, i)))
            .collect();
        self.docked = self
            .pins
            .iter()
            .filter_map(|id| places.get(id.as_str()).copied())
            .collect();
        // Nothing moves away under a dragged icon.
        if !self.dragging {
            self.guests = self.guests();
        }
    }

    /// The worst fit that still counts for a window. Where an app has that name itself, others
    /// that only start the same program do not.
    fn limit(&self, name: &str) -> usize {
        let named = |it: &Entry| it.owns(name).is_some_and(|rank| rank < PROGRAM);
        if self.items.iter().any(named) {
            PROGRAM - 1
        } else {
            PROGRAM
        }
    }

    fn guests(&self) -> Vec<Entry> {
        let mut found: Vec<Entry> = vec![];
        for window in self.open.iter().filter(|_| self.show_guests) {
            let name = window.to_lowercase();
            let limit = self.limit(&name);
            let owns = |it: &Entry| it.owns(&name).filter(|rank| *rank <= limit);
            if self.docked.iter().any(|&i| owns(&self.items[i]).is_some())
                || found.iter().any(|it| owns(it).is_some())
            {
                continue;
            }
            let app = self
                .items
                .iter()
                .filter_map(|it| Some(((owns(it)?, !it.shown), it)))
                .min_by_key(|(rank, _)| *rank);
            found.push(app.map_or_else(|| Entry::stranger(window), |(_, it)| it.clone()));
        }
        found
    }

    /// Which programs have a window now, by the names of their windows.
    pub fn follow<'a>(&mut self, windows: impl Iterator<Item = &'a str>) {
        let mut now: Vec<&str> = vec![];
        for window in windows.filter(|name| !name.is_empty()) {
            if !now.iter().any(|known| known.eq_ignore_ascii_case(window)) {
                now.push(window);
            }
        }
        let is = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        if now.len() == self.open.len() && now.iter().all(|a| self.open.iter().any(|b| is(a, b))) {
            return;
        }
        self.open.retain(|old| now.iter().any(|new| is(old, new)));
        for window in now {
            if !self.open.iter().any(|old| is(old, window)) {
                self.open.push(window.to_owned());
            }
        }
        self.place();
    }

    /// Whether an installed app stands behind this window.
    pub fn knows(&self, window: &str) -> bool {
        let name = window.to_lowercase();
        self.items.iter().any(|it| it.owns(&name).is_some())
    }

    pub fn show_guests(&mut self, show: bool) {
        if std::mem::replace(&mut self.show_guests, show) != show {
            self.place();
        }
    }

    /// The docked apps, then the running ones.
    fn shelved(&self) -> impl Iterator<Item = &Entry> {
        let docked = self.docked.iter().map(|&i| &self.items[i]);
        docked.chain(&self.guests)
    }

    fn entry(&self, index: usize) -> Option<&Entry> {
        if index == self.items.len() {
            self.typed.as_ref()
        } else {
            self.items.get(index)
        }
    }

    fn is_docked(&self, item: &Entry) -> bool {
        item.desktop_id
            .as_ref()
            .is_some_and(|id| self.pins.contains(id))
    }

    /// Show what fits the typed words.
    fn refresh(&mut self) -> Task<Msg> {
        self.selected = 0;
        self.steered = false;
        let query = format!("{}{}", self.query, self.preedit);
        let query = query.trim();
        self.typed = (!self.editing && !query.is_empty()).then(|| {
            Entry::new(
                Kind::Typed,
                query.to_owned(),
                "터미널에 써 두기".into(),
                Look::Glyph(CONSOLE),
                Action::Type,
            )
        });
        let found = if self.editing {
            find_apps(&self.items, query)
        } else {
            find(&self.items, query, &self.used)
        };
        self.lines = found
            .into_iter()
            .filter_map(|index| {
                let it = self.entry(index)?;
                let (name, note) = if self.editing {
                    (shorten(&it.name, 12.5, 76.).0, String::new())
                } else {
                    let (name, width) = shorten(&it.name, 15., 360.);
                    (name, shorten(&it.note, 13., 540. - width).0)
                };
                Some(Line { index, name, note })
            })
            .collect();
        self.scroll()
    }

    fn scroll(&self) -> Task<Msg> {
        let y = if self.editing {
            (self.selected / COLUMNS).saturating_sub(2) as f32 * CELL_HEIGHT
        } else {
            self.selected.saturating_sub(4) as f32 * RESULT_HEIGHT
        };
        operation::scroll_to(RESULTS, operation::AbsoluteOffset { x: 0., y })
    }

    fn step(&mut self, by: isize) -> Task<Msg> {
        let n = self.lines.len() as isize;
        if n == 0 {
            return Task::none();
        }
        // The first key press in the chooser only shows where the selection is.
        if self.editing && self.query.is_empty() && !self.steered {
            self.selected = if by > 0 { 0 } else { n as usize - 1 };
        } else {
            self.selected = (self.selected as isize + by).rem_euclid(n) as usize;
        }
        self.steered = true;
        self.scroll()
    }

    /// The docked apps that exist here.
    fn order(&self) -> Vec<String> {
        self.docked
            .iter()
            .filter_map(|&i| self.items[i].desktop_id.clone())
            .collect()
    }

    fn change(&mut self, change: Change) -> Task<Msg> {
        change.apply(&mut self.pins);
        self.place();
        self.saving += 1;
        background(move || change.save(), |saved| Msg::Saved(saved.flatten()))
    }

    /// Remember what was chosen in search, for the order of later results.
    fn remember(&mut self, item: &Entry) -> Task<Msg> {
        let (Some(file), false) = (used_file(), item.kind == Kind::Typed) else {
            return Task::none();
        };
        *self.used.entry(item.ident()).or_default() += 1;
        let used = self.used.clone();
        background(move || write_used(&file, &used), |_| Msg::Done)
    }

    fn start(&self, mut item: Entry, reuse: bool) -> Task<Msg> {
        if let Action::App(app) = &mut item.action
            && let Some(program) = app.program.take()
            && self.limit(&program) == PROGRAM
        {
            app.aliases.push(program);
        }
        if let Action::Panel(command) = item.action {
            return Task::done(panel(command));
        }
        let run = Task::perform(
            async move {
                // An open panel must let go of the keyboard first, or "close window"
                // and its kind miss their window.
                tokio::time::sleep(Duration::from_millis(70)).await;
                let _ = tokio::task::spawn_blocking(move || item.run(reuse)).await;
            },
            |()| Msg::Done,
        );
        Task::batch([Task::done(Msg::Close), run])
    }

    /// A result was chosen.
    fn choose(&mut self, index: usize) -> Task<Msg> {
        let Some(item) = self.entry(index).cloned() else {
            return Task::none();
        };
        if self.editing {
            let Some(id) = item.desktop_id.clone() else {
                return Task::none();
            };
            let change = if self.is_docked(&item) {
                Change::Remove(id)
            } else {
                Change::Add(id, None)
            };
            return Task::batch([self.change(change), operation::focus(INPUT)]);
        }
        Task::batch([self.remember(&item), self.start(item, false)])
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Search => return self.open(false),
            Msg::Add => return self.open(true),
            Msg::Query(value) => {
                self.query = value;
                // Composed text arrives here once it is complete.
                self.preedit.clear();
                return self.refresh();
            }
            Msg::Preedit(value) => {
                if self.preedit != value {
                    self.preedit = value;
                    return self.refresh();
                }
            }
            Msg::Up | Msg::Down => {
                let by = if self.editing { COLUMNS as isize } else { 1 };
                return self.step(if matches!(msg, Msg::Up) { -by } else { by });
            }
            Msg::Tab(back) => return self.step(if back { -1 } else { 1 }),
            Msg::Submit => {
                let aimed = !self.editing || self.steered || !self.query.is_empty();
                if let Some(line) = self.lines.get(self.selected).filter(|_| aimed) {
                    return self.choose(line.index);
                }
            }
            Msg::Choose(index) => return self.choose(index),
            Msg::Focus => return operation::focus(INPUT),
            Msg::Open(place) => {
                self.dragging = false;
                let Some(item) = self.shelved().nth(place).cloned() else {
                    return Task::none();
                };
                if !self.editing {
                    return self.start(item, true);
                }
                // The next icon slides under the pointer; a double click is still one.
                let now = Instant::now();
                let again = self
                    .changed
                    .is_some_and(|at| now - at < Duration::from_millis(450));
                if let (false, Some(id)) = (again, item.desktop_id) {
                    self.changed = Some(now);
                    return self.change(if place < self.docked.len() {
                        Change::Remove(id)
                    } else {
                        Change::Add(id, None)
                    });
                }
            }
            Msg::Drag(from) => {
                self.dragging = true;
                self.loose = from < self.docked.len();
                self.over_trash = false;
            }
            Msg::Trash(over) => self.over_trash = over,
            Msg::Drop(from, to) => {
                self.dragging = false;
                let away = std::mem::take(&mut self.over_trash);
                let mut order = self.order();
                if from >= order.len() || to >= order.len() {
                    // A running app was let go where it was. Others may have come meanwhile.
                    return self.update(Msg::Cancel);
                }
                let id = order.remove(from);
                if away {
                    return self.change(Change::Remove(id));
                }
                order.insert(to, id);
                return self.change(Change::Order(order));
            }
            Msg::Roll(by) => {
                return operation::scroll_by(SHELF, operation::AbsoluteOffset { x: by, y: 0. });
            }
            Msg::Cancel => {
                self.dragging = false;
                self.over_trash = false;
                self.place();
                // GNOME may have changed the pins meanwhile.
                return self.load();
            }
            Msg::Keep(from, to) => {
                self.dragging = false;
                let app = self.shelved().nth(from);
                let Some(id) = app.and_then(|it| it.desktop_id.clone()) else {
                    self.place();
                    return Task::none();
                };
                let next = self.order().into_iter().nth(to);
                return self.change(Change::Add(id, next));
            }
            Msg::Loaded(Catalog { items, pins }) => {
                self.loading = false;
                let old = self
                    .lines
                    .get(self.selected)
                    .filter(|_| self.steered)
                    .and_then(|line| self.entry(line.index))
                    .map(Entry::ident);
                self.items = items;
                self.can_pin = pins.is_some();
                if let Some(pins) = pins.filter(|_| self.saving == 0 && !self.dragging) {
                    self.pins = pins;
                }
                self.place();
                if !self.shown {
                    return Task::none();
                }
                let task = self.refresh();
                // Keep the row that was picked with the arrow keys.
                if let Some(at) = old.and_then(|old| {
                    self.lines
                        .iter()
                        .position(|line| self.entry(line.index).is_some_and(|it| it.ident() == old))
                }) {
                    self.selected = at;
                    self.steered = true;
                    return self.scroll();
                }
                return task;
            }
            // A drag or a change of our own reads the list when it is done.
            Msg::Pins(pins) if !self.dragging && self.saving == 0 => {
                self.pins = pins;
                self.place();
                if self.docked.len() < self.pins.len() {
                    // Perhaps it was only just installed.
                    return self.load();
                }
            }
            Msg::Saved(saved) => {
                self.saving = self.saving.saturating_sub(1);
                self.error = saved.is_none();
                match saved {
                    None => return self.load(),
                    Some(pins) if self.saving == 0 && !self.dragging => {
                        self.pins = pins;
                        self.place();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Task::none()
    }

    /// Width the dock wants, never more than `room`.
    pub fn width(&self, scale: f32, room: f32) -> f32 {
        self.plan(scale, room).width
    }

    fn plan(&self, scale: f32, room: f32) -> Plan {
        Plan::new(
            [self.docked.len(), self.guests.len()],
            self.can_pin,
            scale,
            room,
        )
    }

    /// `room` is the same as for `width`: while the surface still has its old size, nothing
    /// in it changes its own.
    pub fn view(&self, scale: f32, room: f32) -> Element<'_, Msg> {
        container(self.bar(&self.plan(scale, room)))
            .center(Fill)
            .style(ui::panel)
            .into()
    }

    fn bar(&self, plan: &Plan) -> Element<'_, Msg> {
        let px = plan.px();
        let (words, tone): (_, fn(&Theme) -> text::Style) = if self.error {
            ("저장하지 못했습니다", ui::bad)
        } else {
            ("검색", ui::dim)
        };
        let mut pill = row![ui::icon(g::SEARCH, px(17.)).style(ui::dim)]
            .spacing(px(9.))
            .align_y(Center);
        if plan.pill > px(SHORT_PILL) - 1. {
            pill = pill.push(
                text(words)
                    .size(px(14.))
                    .style(tone)
                    .width(Fill)
                    .wrapping(text::Wrapping::None),
            );
        }
        if plan.pill > px(PILL) - 1. && !self.error {
            pill = pill.push(ui::keycaps_at("⌘ D", plan.px()(1.)));
        }
        let mut line = row![
            space().width(plan.edge),
            button(container(pill).center_y(Fill).clip(true))
                .width(plan.pill)
                .height(plan.tool)
                .padding([0., px(10.)])
                .style(pill_style)
                .on_press(Msg::Search),
            space().width(plan.gap),
        ]
        .align_y(Center);
        let apps = self.docked.len() + self.guests.len();
        if apps > 0 {
            let shelf = Shelf::new(self, plan);
            let shelf: Element<'_, Msg> = if plan.step * apps as f32 + plan.split > plan.shelf {
                scrollable(shelf)
                    .id(SHELF)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::hidden(),
                    ))
                    .width(plan.shelf)
                    .into()
            } else {
                shelf.into()
            };
            line = line.extend([
                shelf,
                space().width(plan.gap).into(),
                container(space().width(1).height(px(24.)))
                    .style(|theme: &Theme| container::background(Tone::of(theme).line))
                    .into(),
                space().width(plan.gap).into(),
            ]);
        }
        line = line.push(tool(plan, g::KEYBOARD, "단축키 안내", false, Msg::Guide));
        if self.dragging && self.loose {
            let over = self.over_trash;
            line = line.push(
                mouse_area(
                    container(ui::icon(g::TRASH, px(18.)).style(ui::bad))
                        .center(plan.tool)
                        .style(move |theme: &Theme| {
                            let t = Tone::of(theme);
                            let back = ui::mix(t.bg, t.bad, if over { 0.34 } else { 0.14 });
                            container::background(back).border(border::rounded(ui::ITEM))
                        }),
                )
                .on_enter(Msg::Trash(true))
                .on_exit(Msg::Trash(false)),
            );
        } else if self.can_pin {
            line = line.push(if self.editing {
                tool(plan, g::CHECK, "닫기", true, Msg::Add)
            } else {
                tool(plan, g::ADD, "독에 추가", false, Msg::Add)
            });
        }
        line.push(space().width(plan.edge)).into()
    }

    pub fn search_view(&self) -> Element<'_, Msg> {
        let input = text_input(
            if self.editing {
                "독에 넣거나 뺄 앱"
            } else {
                "앱, 명령어, 단축키"
            },
            &self.query,
        )
        .id(INPUT)
        .icon(text_input::Icon {
            font: ui::ICON,
            code_point: '\u{f0349}',
            size: Some(19.into()),
            spacing: 11.,
            side: text_input::Side::Left,
        })
        .padding([11, 13])
        .size(16.5)
        .style(ui::field)
        .on_input(Msg::Query)
        .on_submit(Msg::Submit);
        // It takes the keyboard once it is drawn. On a busy machine that can be long after opening.
        let input = sensor(input).on_show(|_| Msg::Focus);
        let results: Element<'_, Msg> = if self.lines.is_empty() {
            container(text("찾는 앱이 없습니다").size(14).style(ui::dim))
                .center_x(Fill)
                .padding(28)
                .into()
        } else if self.editing {
            self.grid()
        } else {
            column(self.lines.iter().enumerate().filter_map(|(at, line)| {
                Some(result(self.entry(line.index)?, line, at == self.selected))
            }))
            .into()
        };
        let mut panel = column![
            row![input, ui::close(Msg::Close)]
                .spacing(8)
                .align_y(Center),
            // A click beside the rows must not take the keyboard from the input.
            mouse_area(ui::scrolling(results).id(RESULTS).width(Fill).height(Fill))
                .on_release(Msg::Focus),
        ]
        .spacing(10);
        if self.error {
            panel = panel.push(
                text("독을 저장하지 못했습니다. 다시 해 보세요.")
                    .size(13)
                    .style(ui::bad),
            );
        }
        panel.into()
    }

    fn grid(&self) -> Element<'_, Msg> {
        let aimed = self.steered || !self.query.is_empty() || !self.preedit.is_empty();
        let mut rows = column![];
        for (r, lines) in self.lines.chunks(COLUMNS).enumerate() {
            let mut cells = row![];
            for (c, line) in lines.iter().enumerate() {
                let chosen = aimed && r * COLUMNS + c == self.selected;
                if let Some(it) = self.items.get(line.index) {
                    cells = cells.push(cell(it, line, self.is_docked(it), chosen));
                }
            }
            for _ in lines.len()..COLUMNS {
                cells = cells.push(space().width(Fill));
            }
            rows = rows.push(cells);
        }
        rows.into()
    }
}

/// Work that may take a while, away from the windows.
fn background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(Option<T>) -> Msg + Send + 'static,
) -> Task<Msg> {
    Task::perform(
        async move { tokio::task::spawn_blocking(work).await.ok() },
        done,
    )
}

/// iced cuts long text off without a mark. Returns the words and their width.
fn shorten(words: &str, size: f32, room: f32) -> (String, f32) {
    let width = |words: &str| {
        iced::advanced::graphics::text::Paragraph::with_text(advanced::Text {
            content: words,
            bounds: Size::INFINITE,
            size: size.into(),
            line_height: text::LineHeight::default(),
            font: ui::SANS,
            align_x: text::Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        })
        .min_width()
    };
    let whole = width(words);
    if whole <= room {
        return (words.to_owned(), whole);
    }
    let ends: Vec<_> = words.char_indices().map(|(i, _)| i).collect();
    let cut = |n: usize| format!("{}…", words[..ends[n]].trim_end());
    let (mut fits, mut over) = (0, ends.len() - 1);
    while fits < over {
        let middle = (fits + over).div_ceil(2);
        if width(&cut(middle)) <= room {
            fits = middle;
        } else {
            over = middle - 1;
        }
    }
    (cut(fits), room)
}

// ---- dock -----------------------------------------------------------------------
const PILL: f32 = 190.;
const SHORT_PILL: f32 = 84.;

/// Every length of the dock in whole pixels, so its surface fits exactly.
#[derive(Debug, PartialEq)]
struct Plan {
    scale: f32,
    edge: f32,
    gap: f32,
    pill: f32,
    /// Between the docked apps and the running ones, with the line.
    split: f32,
    /// Distance between apps, and the width they all get.
    step: f32,
    shelf: f32,
    icon: f32,
    tool: f32,
    width: f32,
}
impl Plan {
    fn new([docked, guests]: [usize; 2], can_pin: bool, scale: f32, room: f32) -> Self {
        let scale = scale.clamp(0.7, 1.6);
        let px = |v: f32| (v * scale).round();
        let (edge, gap, tool) = (px(9.), px(8.), px(36.));
        let apps = (docked + guests) as f32;
        let split = if docked > 0 && guests > 0 {
            gap * 2. + 1.
        } else {
            0.
        };
        let tools = if can_pin { 2. } else { 1. };
        let fixed = |pill: f32| {
            let shelf = if apps > 0. { gap * 2. + 1. } else { 0. };
            edge * 2. + pill + gap + shelf + split + tool * tools
        };
        // The pill gives way first, then the icons, then they scroll.
        let full = px(46.);
        // Key caps do not get smaller, so a small dock goes without them.
        let pills = [px(PILL), px(SHORT_PILL)];
        let pill = pills[usize::from(scale < 0.85)..]
            .iter()
            .copied()
            .find(|pill| fixed(*pill) + full * apps <= room)
            .unwrap_or(tool);
        let space = (room - fixed(pill)).max(0.).floor();
        let step = if apps > 0. {
            (space / apps).floor().clamp(px(30.), full)
        } else {
            full
        };
        let shelf = (step * apps).min(space);
        Self {
            scale,
            edge,
            gap,
            pill,
            split,
            step,
            shelf: shelf + split,
            icon: (step - px(12.)).max(16.),
            tool,
            width: (fixed(pill) + shelf).min(room),
        }
    }
    fn px(&self) -> impl Fn(f32) -> f32 + use<> {
        let scale = self.scale;
        move |v| (v * scale).round()
    }
}

fn pill_style(theme: &Theme, status: button::Status) -> button::Style {
    let t = Tone::of(theme);
    let mut s = ui::ghost(theme, status);
    s.border = border::rounded(ui::ITEM).width(1).color(t.line);
    if status == button::Status::Active {
        s.background = Some(t.field.into());
    }
    s
}

fn tool<'a>(
    plan: &Plan,
    glyph: &'static str,
    name: &'static str,
    on: bool,
    message: Msg,
) -> Element<'a, Msg> {
    let px = plan.px();
    mouse_area(
        button(ui::icon(glyph, px(18.)).width(Fill).height(Fill))
            .width(plan.tool)
            .height(plan.tool)
            .padding(0)
            .style(move |theme: &Theme, status| {
                let mut s = ui::pick(on)(theme, status);
                if on {
                    s.text_color = Tone::of(theme).accent;
                } else if status == button::Status::Active {
                    s.text_color = Tone::of(theme).dim;
                }
                s
            })
            .on_press(message),
    )
    .on_enter(Msg::Hint(name.into(), Some(name.into())))
    .on_exit(Msg::Hint(name.into(), None))
    .into()
}

/// The name of its hints.
const SHELF: &str = "shelf";
/// The docked apps, a line and the running ones. What the pointer does lives in the widget: a message per motion
/// would redraw every surface of the desktop.
struct Shelf<'a> {
    icons: Vec<Element<'a, Msg>>,
    names: Vec<&'a str>,
    lit: Vec<bool>,
    /// Which of them can be docked.
    known: Vec<bool>,
    docked: usize,
    split: f32,
    step: f32,
    icon: f32,
    scale: f32,
    editing: bool,
    can_pin: bool,
}

#[derive(Debug, Default)]
struct Hold {
    hover: Option<usize>,
    /// What the hint says about it.
    words: Option<String>,
    /// The name of the pressed app.
    name: String,
    /// The pressed app and where the pointer was.
    press: Option<(usize, Point)>,
    /// Where the pointer is while the app follows it.
    drag: Option<f32>,
    to: usize,
    /// A running app was dragged over the line, to the docked ones.
    join: bool,
}
impl Hold {
    /// The place an app is shown at while another one is dragged past it.
    fn place(&self, i: usize) -> usize {
        match (self.press, self.drag) {
            (Some((from, _)), Some(_)) if i == from => self.to,
            (Some((from, _)), Some(_)) => {
                let rest = i - usize::from(i > from);
                rest + usize::from(rest >= self.to)
            }
            _ => i,
        }
    }
}

impl<'a> Shelf<'a> {
    fn new(dock: &'a Dock, plan: &Plan) -> Self {
        let open: Vec<_> = dock.open.iter().map(|name| name.to_lowercase()).collect();
        let open: Vec<_> = open.iter().map(|name| (name, dock.limit(name))).collect();
        let lit = |it: &Entry| {
            let owns =
                |(name, limit): &(&String, usize)| it.owns(name).is_some_and(|r| r <= *limit);
            open.iter().any(owns)
        };
        Self {
            icons: dock.shelved().map(|it| face(it, plan.icon)).collect(),
            names: dock.shelved().map(|it| it.name.as_str()).collect(),
            lit: dock.shelved().map(lit).collect(),
            known: dock.shelved().map(|it| it.desktop_id.is_some()).collect(),
            docked: dock.docked.len(),
            split: plan.split,
            step: plan.step,
            icon: plan.icon,
            scale: plan.scale,
            editing: dock.editing,
            can_pin: dock.can_pin,
        }
    }
    /// How many icons stand in front of the line.
    fn front(&self, hold: &Hold) -> usize {
        self.docked + usize::from(hold.join)
    }
    /// The left end of the place an icon is shown at.
    fn left(&self, hold: &Hold, i: usize) -> f32 {
        let place = hold.place(i);
        let split = if place < self.front(hold) {
            0.
        } else {
            self.split
        };
        place as f32 * self.step + split
    }
    /// The icon at this distance from the left.
    fn under(&self, x: f32) -> Option<usize> {
        let line = self.docked as f32 * self.step;
        let x = match x - line {
            past if past < 0. => x,
            past if past < self.split => return None,
            _ => x - self.split,
        };
        Some(((x / self.step) as usize).min(self.icons.len().saturating_sub(1)))
    }
    /// Where a dragged icon would go, and whether it crossed the line to get there.
    fn goal(&self, hold: &Hold, from: usize, x: f32) -> (usize, bool) {
        let place = (x / self.step).max(0.) as usize;
        if from < self.docked {
            return (place.min(self.docked - 1), false);
        }
        let line = self.front(hold) as f32 * self.step + self.split / 2.;
        if self.docked > 0 && self.known[from] && x < line {
            (place.min(self.docked), true)
        } else {
            (from, false)
        }
    }
    fn height(&self) -> f32 {
        (46. * self.scale).round()
    }
}

impl Widget<Msg, Theme, Renderer> for Shelf<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Hold>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Hold::default())
    }
    fn children(&self) -> Vec<Tree> {
        self.icons.iter().map(Tree::new).collect()
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.icons);
        let hold: &mut Hold = tree.state.downcast_mut();
        // The pressed app may have ended, and its neighbour stands there now.
        let gone = |(i, _)| self.names.get(i) != Some(&hold.name.as_str());
        if hold.drag.is_none() && hold.press.is_some_and(gone) {
            hold.press = None;
        }
    }
    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        let hold: &Hold = tree.state.downcast_ref();
        let limits = layout::Limits::new(Size::ZERO, Size::new(self.icon, self.icon));
        let side = ((self.step - self.icon) / 2.).round();
        let top = (21. * self.scale - self.icon / 2.).round();
        let left: Vec<_> = (0..self.icons.len()).map(|i| self.left(hold, i)).collect();
        let icons = self
            .icons
            .iter_mut()
            .zip(&mut tree.children)
            .zip(left)
            .map(|((icon, tree), left)| {
                let x = left + side;
                icon.as_widget_mut()
                    .layout(tree, renderer, &limits)
                    .move_to(Point::new(x, top))
            })
            .collect();
        let width = self.step * self.icons.len() as f32 + self.split;
        layout::Node::with_children(Size::new(width, self.height()), icons)
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Msg>,
        viewport: &Rectangle,
    ) {
        use mouse::{Button::*, Event::*};
        let hold: &mut Hold = tree.state.downcast_mut();
        let bounds = layout.bounds();
        let over = cursor.position_in(bounds).and_then(|p| self.under(p.x));
        match event {
            Event::Mouse(ButtonPressed(Left)) => {
                if let (Some(i), Some(at)) = (over, cursor.position()) {
                    hold.press = Some((i, at));
                    hold.name = self.names[i].to_owned();
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            Event::Mouse(ButtonPressed(Right)) if over.is_some() && self.can_pin => {
                shell.publish(Msg::Hint(SHELF.into(), None));
                shell.publish(Msg::Add);
                shell.capture_event();
            }
            Event::Mouse(ButtonReleased(Left)) => {
                if let Some((from, _)) = hold.press.take() {
                    if hold.drag.take().is_some() {
                        shell.publish(if std::mem::take(&mut hold.join) {
                            Msg::Keep(from, hold.to)
                        } else {
                            Msg::Drop(from, hold.to)
                        });
                        shell.invalidate_layout();
                        shell.request_redraw();
                        // The names are still in the old order.
                        return;
                    } else if over == Some(from) {
                        shell.publish(Msg::Hint(SHELF.into(), None));
                        shell.publish(Msg::Open(from));
                    }
                    shell.request_redraw();
                }
            }
            // iced scrolls sideways only with a wheel that turns sideways.
            Event::Mouse(WheelScrolled { delta })
                if over.is_some() && bounds.width > viewport.width =>
            {
                let (x, y) = match *delta {
                    mouse::ScrollDelta::Lines { x, y } => (x * 60., y * 60.),
                    mouse::ScrollDelta::Pixels { x, y } => (x, y),
                };
                if y.abs() > x.abs() {
                    shell.publish(Msg::Roll(-y));
                }
            }
            // A held button keeps the pointer here, so something took it away: the lock screen.
            Event::Mouse(CursorLeft) => {
                hold.press = None;
                hold.join = false;
                if hold.drag.take().is_some() {
                    shell.publish(Msg::Cancel);
                    shell.invalidate_layout();
                    shell.request_redraw();
                }
            }
            Event::Mouse(CursorMoved { .. }) => {
                if let (Some((from, start)), Some(at)) = (hold.press, cursor.position()) {
                    // A slip of the hand is still a click.
                    if hold.drag.is_none() && self.can_pin && at.distance(start) > 8. {
                        hold.to = from;
                        hold.drag = Some(0.);
                        shell.publish(Msg::Drag(from));
                    }
                    if hold.drag.is_some() {
                        let x = at.x - bounds.x;
                        hold.drag = Some(x);
                        let goal = self.goal(hold, from, x);
                        if (hold.to, hold.join) != goal {
                            (hold.to, hold.join) = goal;
                            shell.invalidate_layout();
                        }
                        shell.request_redraw();
                    }
                }
            }
            _ => {}
        }
        let hover = over.filter(|_| hold.drag.is_none());
        if std::mem::replace(&mut hold.hover, hover) != hover {
            shell.request_redraw();
        }
        // Another app may have come under the resting pointer, or the chooser was closed.
        let words = hover.map(|i| match self.names[i] {
            name if self.editing && i < self.docked => format!("{name} 빼기"),
            name if self.editing && self.known[i] => format!("{name} 고정"),
            name => name.to_owned(),
        });
        if hold.words != words {
            hold.words.clone_from(&words);
            shell.publish(Msg::Hint(SHELF.into(), words));
        }
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        let hold: &Hold = tree.state.downcast_ref();
        if hold.drag.is_some() {
            mouse::Interaction::Grabbing
        } else if cursor
            .position_in(layout.bounds())
            .is_some_and(|p| self.under(p.x).is_some())
        {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let hold: &Hold = tree.state.downcast_ref();
        let t = Tone::of(theme);
        let bounds = layout.bounds();
        let pulled = hold.press.filter(|_| hold.drag.is_some()).map(|p| p.0);
        if self.split > 0. {
            let tall = (24. * self.scale).round();
            let x = self.front(hold) as f32 * self.step + (self.split / 2.).floor();
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + x,
                        y: bounds.y + ((bounds.height - tall) / 2.).round(),
                        width: 1.,
                        height: tall,
                    },
                    ..Default::default()
                },
                t.line,
            );
        }
        for (i, ((icon, tree), at)) in self
            .icons
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .enumerate()
        {
            let tile = Rectangle {
                x: bounds.x + self.left(hold, i) + 1.,
                width: self.step - 2.,
                ..bounds
            };
            let pressed = hold.press.is_some_and(|p| p.0 == i);
            let back = match () {
                _ if pulled == Some(i) => Some(t.hover),
                _ if hold.hover != Some(i) => None,
                _ if self.editing && i < self.docked => Some(ui::mix(t.bg, t.bad, 0.3)),
                _ if self.editing && self.known[i] => Some(ui::mix(t.bg, t.accent, 0.3)),
                _ if pressed => Some(t.press),
                _ => Some(t.hover),
            };
            if let Some(back) = back {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: tile,
                        border: border::rounded(ui::CARD),
                        ..Default::default()
                    },
                    back,
                );
            }
            if pulled != Some(i) {
                icon.as_widget()
                    .draw(tree, renderer, theme, style, at, cursor, viewport);
            }
            if self.lit.get(i) == Some(&true) {
                let size = (4. * self.scale).round();
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: (tile.center_x() - size / 2.).round(),
                            y: tile.y + (41. * self.scale).round(),
                            width: size,
                            height: size,
                        },
                        border: border::rounded(size / 2.),
                        ..Default::default()
                    },
                    t.text,
                );
            }
        }
        if let (Some(i), Some(x)) = (pulled, hold.drag)
            && let Some(at) = layout.children().nth(i)
        {
            let shift = Vector::new(bounds.x + x - at.bounds().center_x(), 0.);
            renderer.with_layer(*viewport, |renderer| {
                renderer.with_translation(shift, |renderer| {
                    self.icons[i].as_widget().draw(
                        &tree.children[i],
                        renderer,
                        theme,
                        style,
                        at,
                        cursor,
                        &Rectangle::INFINITE,
                    );
                });
            });
        }
    }
}
impl<'a> From<Shelf<'a>> for Element<'a, Msg> {
    fn from(shelf: Shelf<'a>) -> Self {
        Self::new(shelf)
    }
}

// ---- search ---------------------------------------------------------------------
fn face<'a>(item: &'a Entry, size: f32) -> Element<'a, Msg> {
    match &item.look {
        Look::Picture(file) => ui::app_icon(file.as_ref(), &item.name, size),
        Look::Glyph(glyph) => container(ui::icon(*glyph, (size * 0.72).round()).style(ui::dim))
            .center(size)
            .into(),
    }
}

fn result<'a>(item: &'a Entry, line: &'a Line, chosen: bool) -> Element<'a, Msg> {
    let plain = |words: &'a str| text(words).wrapping(text::Wrapping::None);
    let mut content = row![
        face(item, 28.),
        plain(&line.name).size(15),
        space::horizontal()
    ]
    .spacing(12)
    .align_y(Center);
    for keys in item.keys.iter().take(2) {
        content = content.push(ui::keycaps(keys));
    }
    if item.keys.is_empty() && !line.note.is_empty() {
        content = content.push(plain(&line.note).size(13).style(ui::dim));
    }
    button(content.height(Fill))
        .on_press(Msg::Choose(line.index))
        .width(Fill)
        .height(RESULT_HEIGHT)
        .padding([0, 12])
        .clip(true)
        .style(ui::pick(chosen))
        .into()
}

fn cell<'a>(item: &'a Entry, line: &'a Line, docked: bool, chosen: bool) -> Element<'a, Msg> {
    let content = button(
        column![
            face(item, 36.),
            text(&line.name).size(12.5).wrapping(text::Wrapping::None)
        ]
        .width(Fill)
        .spacing(5)
        .align_x(Center),
    )
    .on_press(Msg::Choose(line.index))
    .width(Fill)
    .height(CELL_HEIGHT - 4.)
    .padding([8, 2])
    .style(move |theme: &Theme, status| {
        let t = Tone::of(theme);
        let mut s = ui::pick(docked)(theme, status);
        if chosen && !docked {
            s.background = Some(t.chosen.into());
        }
        s.border = border::rounded(ui::CARD);
        if docked {
            let color = if chosen { t.strong } else { t.accent };
            s.border = s.border.width(1.5).color(color);
        }
        s
    });
    let content = container(content).padding(2).width(Fill);
    if line.name == item.name {
        content.into()
    } else {
        ui::tip(content, &item.name, iced::widget::tooltip::Position::Bottom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, body: &str) -> Option<Entry> {
        let source = format!("[Desktop Entry]\nType=Application\n{body}");
        desktop_entry(PathBuf::from(id), id, &source, &mut Default::default())
    }
    fn command(name: &str, about: &str) -> Entry {
        Entry::new(
            Kind::Command,
            name.into(),
            about.into(),
            Look::Glyph(CONSOLE),
            Action::Type,
        )
    }
    fn names(items: &[Entry], query: &str) -> Vec<String> {
        find(items, query, &Used::default())
            .into_iter()
            .map(|i| items.get(i).map_or("?".into(), |it| it.name.clone()))
            .collect()
    }

    #[test]
    fn local_app_labels_ignore_secondary_desktop_actions() {
        let entry = app(
            "google-chrome.desktop",
            "Name=Google Chrome\nName[ko]=구글 크롬\n[Desktop Action NewWindow]\nName[ko]=새 창\n",
        )
        .unwrap();
        assert_eq!(entry.name, "구글 크롬");
        assert!(entry.fit(&tokens("크롬")).is_some());
        assert!(entry.fit(&tokens("zmfha")).is_some());
        assert!(app("hidden.desktop", "Name=Hidden\nHidden=true").is_none());
    }

    #[test]
    fn apps_that_cannot_start_are_left_out_and_hidden_ones_kept_for_the_dock() {
        assert!(app("a.desktop", "Name=A\nExec=/nowhere/at-all %U").is_none());
        assert!(app("a.desktop", "Name=A\nTryExec=no-such-program-here\nExec=sh").is_none());
        assert!(app("a.desktop", "Name=A\nExec=sh -c true").unwrap().shown);
        for hidden in ["NoDisplay=true", "OnlyShowIn=GNOME;", "NotShowIn=niri;KDE;"] {
            let entry = app("a.desktop", &format!("Name=A\nExec=sh\n{hidden}")).unwrap();
            assert!(!entry.shown, "{hidden}");
        }
        assert!(
            app("a.desktop", "Name=A\nExec=sh\nOnlyShowIn=GNOME;niri;")
                .unwrap()
                .shown
        );
    }

    #[test]
    fn a_program_registered_twice_is_shown_once() {
        let body = "Name=Google Chrome\nExec=sh %U";
        let mut items = vec![
            app("google-chrome.desktop", body).unwrap(),
            app("com.google.Chrome.desktop", body).unwrap(),
            app("other.desktop", "Name=Google Chrome\nExec=env").unwrap(),
        ];
        hide_twins(&mut items);
        assert_eq!(
            items.iter().map(|it| it.shown).collect::<Vec<_>>(),
            [true, false, true]
        );
    }

    #[test]
    fn nicknames_need_a_whole_part_of_the_id() {
        assert!(nickname("com.google.Chrome").contains("크롬"));
        assert!(nickname("org.vim.Vim").contains('빔'));
        assert!(nickname("westerm").contains("웨스텀"));
        for id in ["md.obsidian.Obsidian", "chrome-pwa-Default", "zoomify"] {
            assert_eq!(nickname(id), "", "{id}");
        }
    }

    #[test]
    fn reads_compiled_translations() {
        let pairs = [("", "header"), ("Disks", "디스크"), ("Empty", "")];
        let (mut table, mut text) = (vec![], vec![]);
        for side in [0, 1] {
            for pair in pairs {
                let s = if side == 0 { pair.0 } else { pair.1 };
                table.extend((s.len() as u32).to_le_bytes());
                table.extend((28 + 48 + text.len() as u32).to_le_bytes());
                text.extend(s.as_bytes());
                text.push(0);
            }
        }
        let mut mo = vec![];
        for n in [0x9504_12de, 0, 3, 28, 28 + 24, 0, 0] {
            mo.extend(u32::to_le_bytes(n));
        }
        mo.extend(table);
        mo.extend(text);
        assert_eq!(message(&mo, "Disks"), Some("디스크"));
        assert_eq!(message(&mo, "Empty"), None);
        assert_eq!(message(&mo, "Clocks"), None);
        assert_eq!(message(&mo[..40], "Disks"), None);
        assert_eq!(message(b"text", "Disks"), None);
    }

    #[test]
    fn keyboard_layout_search() {
        assert_eq!(typed_keys("크롬"), "zmfha");
        assert_eq!(typed_keys("ㅗ새ㅔ"), "htop");
        assert_eq!(typed_keys("한글"), "gksrmf");
        assert_eq!(typed_keys("ㅎ"), "g");
        assert_eq!(key_caps("Mod+Shift+F"), "⌘ ⇧ F");
        assert_eq!(key_caps("Ctrl+Print"), "⌃ PrtSc");
    }

    #[test]
    fn ranks_names_before_descriptions_and_keywords() {
        let mut calc = app("calc.desktop", "Name=Calculator\nName[ko]=계산기\nExec=sh").unwrap();
        calc.index("Calculator", "sums office");
        let items = vec![
            command("calcurse", "text-based calendar"),
            command("units", "calculator for units"),
            calc,
            app("x.desktop", "Name=Office\nExec=sh").unwrap(),
            command("x-sums", ""),
        ];
        assert_eq!(names(&items, "calc"), ["계산기", "calcurse", "units", "?"]);
        assert_eq!(names(&items, "sums"), ["계산기", "x-sums", "?"]);
        assert_eq!(names(&items, "office"), ["Office", "계산기", "?"]);
        // Forgotten 한/영 switch, and a syllable that is still being composed.
        assert_eq!(names(&items, "rPtksrl")[0], "계산기");
        assert_eq!(names(&items, "계사")[0], "계산기");
        assert_eq!(names(&items, "ㄱ")[0], "계산기");
        // Words of the interface are not part of a command.
        assert_eq!(names(&items, "입력"), ["?"]);
        assert_eq!(names(&items, "sj"), ["?"]);
    }

    #[test]
    fn typed_text_comes_first_only_after_a_known_command() {
        let items = vec![command("NetworkManager", ""), command("ls", "list")];
        assert_eq!(names(&items, "NetworkManager --version"), ["?"]);
        assert_eq!(names(&items, "ls list"), ["?", "ls"]);
        assert_eq!(names(&items, "ls"), ["ls", "?"]);
    }

    #[test]
    fn often_used_entries_rise() {
        let items = vec![
            app("a.desktop", "Name=Alpha\nExec=sh").unwrap(),
            app("b.desktop", "Name=Alpine\nExec=sh").unwrap(),
            command("alp", ""),
        ];
        let used = Used::from([("앱:Alpine".into(), 2), ("명령어:alp".into(), 5)]);
        assert_eq!(find(&items, "", &used), [2, 1, 0]);
        assert_eq!(find(&items, "", &Used::default()), [0, 1]);
        assert_eq!(find(&items, "alpi", &used), [1, 3]);
        assert_eq!(find(&items, "al", &used), [1, 2, 0, 3]);
    }

    #[test]
    fn usage_file_keeps_its_format() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("niri-search/used.json");
        assert!(read_used(&file).is_empty());
        write_used(&file, &Used::from([("앱:btop++".into(), 3)])).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"앱:btop++":3}"#);
        fs::write(
            &file,
            r#"{"앱:Google Chrome":2,"앱:bad":"x","앱:half":1.5}"#,
        )
        .unwrap();
        assert_eq!(
            read_used(&file),
            Used::from([("앱:Google Chrome".into(), 2)])
        );
    }

    #[test]
    fn shortcuts_come_from_binds_only() {
        let kdl = r##"
            layout { default-column-width { proportion 0.5; } }
            // binds { Mod+X { quit; } }
            binds {
                Mod+D repeat=false hotkey-overlay-title="a { b" { spawn-sh r#"exec "$HOME/bin/niri-desktop" search"#; }
                Mod+Shift+C { spawn-sh r#"exec "$HOME/bin/niri-desktop" control"#; }
                XF86AudioPlay  { spawn-sh "playerctl play-pause"; }
                XF86AudioPause { spawn-sh "playerctl play-pause"; }
                XF86MonBrightnessUp { spawn "brightnessctl" "--class=backlight" "set" "+10%"; }
                Mod+Left { focus-column-left; }
                Mod+H { focus-column-left; }
                Mod+WheelScrollUp { focus-column-left; }
                Mod { release { toggle-overview; } }
                /-Mod+Z { quit; }
                Mod+3 { focus-workspace 3; }
                Mod+N hotkey-overlay-title="메모  [ ⌘N ]" { spawn "notes"; }
                Mod+I hotkey-overlay-title="와이파이" { spawn "niri-desktop" "wifi"; }
                Super+Alt+L { spawn-sh r#""$HOME/bin/niri-desktop" lock || exec swaylock"#; }
                Mod+P { spawn "unknown"; }
                Mod+J { some-new-action; }
            }
        "##;
        let (panels, found) = shortcuts(&[kdl.into()]);
        assert_eq!(panels["control"], ["⌘ ⇧ C"]);
        let list: Vec<_> = found
            .iter()
            .map(|it| (it.name.as_str(), it.keys.join("|")))
            .collect();
        assert_eq!(
            list,
            [
                ("재생/일시정지", String::new()),
                ("화면 밝게", String::new()),
                ("왼쪽 창으로 이동", "⌘ ←|⌘ H".into()),
                ("전체 창 한눈에 보기", "⌘".into()),
                ("3번 작업공간으로 이동", "⌘ 3".into()),
                ("메모", "⌘ N".into()),
                ("와이파이", "⌘ I".into()),
                ("화면 잠금", "⌘ ⌥ L".into()),
                ("some-new-action", "⌘ J".into()),
            ]
        );
        assert_eq!(found[0].call(), ["spawn-sh", "--", "playerctl play-pause"]);
        assert_eq!(
            found[1].call(),
            [
                "spawn",
                "--",
                "brightnessctl",
                "--class=backlight",
                "set",
                "+10%"
            ]
        );
    }

    #[test]
    fn the_shipped_keys_all_have_names() {
        let (panels, found) = shortcuts(&[include_str!("../config/niri/config.kdl").into()]);
        assert!(panels.contains_key("control") && panels.contains_key("search"));
        for name in [
            "소리 키우기",
            "마이크 끄기/켜기",
            "다음 곡",
            "화면 어둡게",
            "터치패드 켜기/끄기",
            "화면 잠금",
        ] {
            assert!(found.iter().any(|it| it.name == name), "{name}");
        }
        for it in &found {
            assert!(!it.name.is_ascii(), "{}", it.name);
        }
    }

    #[test]
    fn gsettings_lists_survive_a_round_trip() {
        assert_eq!(favorite_ids("@as []"), Some(vec![]));
        let ids = favorite_ids(r#"['a.desktop', 'b.desktop', "c'd.desktop"]"#).unwrap();
        assert_eq!(ids, ["a.desktop", "b.desktop", "c'd.desktop"]);
        assert_eq!(
            favorite_ids(&serde_json::to_string(&ids).unwrap()),
            Some(ids)
        );
        assert_eq!(favorite_ids("['incomplete]"), None);
    }

    #[test]
    fn apps_of_the_other_desktop_keep_their_places() {
        let list = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        let changed = |change: Change| {
            let mut pins = list("a gone b c a");
            change.apply(&mut pins);
            pins.join(" ")
        };
        assert_eq!(changed(Change::Order(list("c a b"))), "c gone a b");
        // An app that was removed meanwhile does not come back.
        assert_eq!(changed(Change::Order(list("c x a b"))), "c gone a b");
        assert_eq!(changed(Change::Add("new".into(), None)), "a gone b c new");
        let before = |id: &str| Change::Add("new".into(), Some(id.into()));
        assert_eq!(changed(before("b")), "a gone new b c");
        assert_eq!(changed(before("left meanwhile")), "a gone b c new");
        assert_eq!(changed(Change::Add("b".into(), None)), "a gone b c");
        assert_eq!(changed(Change::Remove("a".into())), "gone b c");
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
    fn apps_start_the_way_they_ask_for() {
        let start = |body: &str| app("org.demo.App.desktop", body).unwrap().call()[2..].join(" ");
        assert_eq!(
            start("Name=A\nExec=sh -c 'a b' %F\nTerminal=true"),
            "ghostty -e sh -c a b"
        );
        assert_eq!(
            start("Name=A\nExec=sh\nDBusActivatable=true"),
            "gapplication launch org.demo.App"
        );
        assert_eq!(start("Name=A\nExec=sh"), "gio launch org.demo.App.desktop");
        assert_eq!(
            split_words(r#"a "b \"c\"" d\ e '' 'f\g'"#),
            ["a", "b \"c\"", "d e", "", r"f\g"]
        );
    }

    #[test]
    fn terminal_input_never_includes_an_enter_key() {
        for line in ["ls -la", "echo \\n\n\r\u{1b}"] {
            for zsh in [None, Some(Path::new("/tmp"))] {
                let typed = prompt(line, zsh).join(" ");
                assert!(!typed.contains(['\n', '\r', '\u{1b}']));
                assert!(typed.contains(line.split_whitespace().next().unwrap()));
            }
        }
    }

    #[test]
    fn the_dock_is_exactly_as_wide_as_its_surface() {
        let items: Vec<_> = (0..24)
            .map(|i| {
                let id = format!("app{i}.desktop");
                app(&id, &format!("Name=App {i}\nExec=sh")).unwrap()
            })
            .collect();
        let ids: Vec<_> = items
            .iter()
            .filter_map(|it| it.desktop_id.clone())
            .collect();
        let items = Arc::new(items);
        for pins in [0, 1, 7, 24] {
            let mut list = ids[..pins].to_vec();
            list.push("not-installed.desktop".into());
            let mut dock = Dock::with(items.clone(), Some(list));
            // Every other one of them runs as well, and something unknown.
            let running = ids
                .iter()
                .step_by(2)
                .map(|id| id.trim_end_matches(".desktop"));
            dock.follow(running.chain(["unknown"]));
            for scale in [0.7, 1., 1.15, 1.6] {
                for room in [420., 740., 1252., 1892.] {
                    let wide = dock.width(scale, room);
                    let plan = dock.plan(scale, room);
                    let drawn = ui::natural(dock.bar(&plan), f32::INFINITY).width;
                    assert_eq!(drawn, wide, "{pins} apps, scale {scale}, room {room}");
                    assert!(wide <= room);
                    // The view only knows its surface, and must come to the same plan.
                    assert_eq!(dock.plan(scale, wide.ceil()), plan);
                }
            }
        }
    }

    #[test]
    fn the_dock_keeps_hidden_apps_and_skips_missing_ones() {
        let items = vec![
            app("a.desktop", "Name=A\nExec=sh").unwrap(),
            app("b.desktop", "Name=B\nExec=sh\nNoDisplay=true").unwrap(),
        ];
        let pins = ["gone.desktop", "b.desktop"].map(String::from).to_vec();
        let mut dock = Dock::with(Arc::new(items), Some(pins));
        assert_eq!(dock.docked, [1]);
        // Dropping changes the order on screen at once.
        dock.pins.push("a.desktop".into());
        dock.place();
        let _ = dock.update(Msg::Drag(0));
        let _ = dock.update(Msg::Pins(vec![]));
        let _ = dock.update(Msg::Drop(1, 0));
        assert_eq!(dock.pins, ["gone.desktop", "a.desktop", "b.desktop"]);
        assert_eq!(dock.docked, [0, 1]);
    }

    #[test]
    fn running_apps_stand_behind_the_docked_ones() {
        let items = vec![
            app("a.desktop", "Name=A\nExec=sh").unwrap(),
            app("b.desktop", "Name=B\nExec=sh\nStartupWMClass=Bee").unwrap(),
            app(
                "old-b.desktop",
                "Name=Old B\nExec=sh\nStartupWMClass=bee\nNoDisplay=true",
            )
            .unwrap(),
            app("niri-settings.desktop", "Name=x\nExec=sh").unwrap(),
        ];
        let mut dock = Dock::with(Arc::new(items), Some(vec!["a.desktop".into()]));
        let names = |dock: &Dock| {
            dock.shelved()
                .map(|it| it.name.clone())
                .collect::<Vec<_>>()
                .join(" ")
        };
        dock.follow(["A", "org.example.Thing", "", "bee", "BEE"].into_iter());
        assert_eq!(names(&dock), "A Thing B");
        // They keep the order in which they came, wherever their windows are moved.
        dock.follow(["bee", "org.example.Thing", "niri-settings"].into_iter());
        assert_eq!(names(&dock), "A Thing B 설정");
        // Nothing moves while an icon is dragged, and everything is right afterwards.
        let _ = dock.update(Msg::Drag(1));
        dock.follow(["bee"].into_iter());
        assert_eq!(names(&dock), "A Thing B 설정");
        let _ = dock.update(Msg::Drop(1, 1));
        assert_eq!(names(&dock), "A B");
        // Docked between the others, it does not appear twice.
        let _ = dock.update(Msg::Drag(1));
        let _ = dock.update(Msg::Keep(1, 0));
        assert_eq!(dock.pins, ["b.desktop", "a.desktop"]);
        assert_eq!(names(&dock), "B A");
        // Thrown out of the dock, it is still running.
        let _ = dock.update(Msg::Drag(0));
        let _ = dock.update(Msg::Trash(true));
        let _ = dock.update(Msg::Drop(0, 0));
        assert_eq!(names(&dock), "A B");
        dock.show_guests(false);
        assert_eq!(names(&dock), "A");
    }

    #[test]
    fn a_running_app_is_docked_by_dragging_it_over_the_line() {
        let item = |i| app(&format!("{i}.desktop"), "Name=A\nExec=sh").unwrap();
        let pins = (0..3).map(|i| format!("{i}.desktop")).collect();
        let mut dock = Dock::with(Arc::new((0..5).map(item).collect()), Some(pins));
        dock.follow(["3", "4", "unknown"].into_iter());
        let plan = dock.plan(1., 2000.);
        let shelf = Shelf::new(&dock, &plan);
        assert_eq!((plan.step, plan.split), (46., 17.));
        assert_eq!(shelf.lit, [false, false, false, true, true, true]);
        assert_eq!(shelf.under(137.), Some(2));
        assert_eq!(shelf.under(145.), None);
        assert_eq!(shelf.under(156.), Some(3));
        assert_eq!(shelf.under(5000.), Some(5));
        let mut hold = Hold {
            press: Some((4, Point::ORIGIN)),
            drag: Some(0.),
            to: 4,
            ..Hold::default()
        };
        let places = |hold: &Hold| (0..6).map(|i| shelf.left(hold, i)).collect::<Vec<_>>();
        assert_eq!(shelf.goal(&hold, 4, 170.), (4, false));
        assert_eq!(places(&hold), [0., 46., 92., 155., 201., 247.]);
        assert_eq!(shelf.goal(&hold, 4, 60.), (1, true));
        (hold.to, hold.join) = (1, true);
        assert_eq!(places(&hold), [0., 92., 138., 201., 46., 247.]);
        // At the end of the docked ones, and back to where it was.
        assert_eq!(shelf.goal(&hold, 4, 180.), (3, true));
        assert_eq!(shelf.goal(&hold, 4, 200.), (4, false));
        // Nobody could start this one again.
        assert_eq!(shelf.goal(&hold, 5, 60.), (5, false));
        // A docked one stays on its side.
        assert_eq!(shelf.goal(&Hold::default(), 0, 900.), (2, false));
    }

    #[test]
    fn the_picked_row_stays_when_the_list_is_read_again() {
        let list = |names: &[&str]| Arc::new(names.iter().map(|n| command(n, "")).collect());
        let mut dock = Dock::with(list(&["aa", "ab"]), None);
        dock.shown = true;
        dock.query = "a".into();
        let _ = dock.refresh();
        let _ = dock.update(Msg::Tab(false));
        assert_eq!(dock.lines[dock.selected].name, "ab");
        let fresh = Catalog {
            items: list(&["a", "aaa", "aa", "ab"]),
            pins: None,
        };
        let _ = dock.update(Msg::Loaded(fresh.clone()));
        assert_eq!(dock.lines[dock.selected].name, "ab");
        // Without a choice of its own the best match is taken.
        let _ = dock.refresh();
        let _ = dock.update(Msg::Loaded(fresh));
        assert_eq!(dock.lines[dock.selected].name, "a");
        // Going up from the first row leads to the typed text.
        let _ = dock.update(Msg::Up);
        assert_eq!(dock.lines[dock.selected].index, dock.items.len());
    }

    #[test]
    fn icons_step_aside_for_the_dragged_one() {
        let order = |from, to| {
            let hold = Hold {
                press: Some((from, Point::ORIGIN)),
                drag: Some(0.),
                to,
                ..Hold::default()
            };
            (0..4).map(|i| hold.place(i)).collect::<Vec<_>>()
        };
        assert_eq!(order(0, 2), [2, 0, 1, 3]);
        assert_eq!(order(3, 1), [0, 2, 3, 1]);
        assert_eq!(order(1, 1), [0, 1, 2, 3]);
    }

    #[test]
    fn long_words_end_in_a_mark() {
        let (short, _) = shorten("Files", 15., 300.);
        assert_eq!(short, "Files");
        let (cut, width) = shorten("Advanced Network Configuration", 12.5, 76.);
        assert!(cut.ends_with('…') && width <= 76.);
        assert!(shorten(&cut, 12.5, 76.).0 == cut);
    }
}
