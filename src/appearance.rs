//! Wallpaper and theme: the colours of every surface, the picture behind the windows,
//! and the editor that changes both. Original photos are never modified.
use crate::{
    Message, ipc,
    ui::{self, Tone, g},
};
use iced::{
    Alignment::Center,
    Color, Element, Event, Fill, Gradient, Point, Radians, Rectangle, Renderer, Size, Task, Theme,
    border,
    futures::{SinkExt, Stream, StreamExt, stream},
    gradient, mouse, task,
    theme::Palette,
    widget::{
        button, canvas, column, container, hover, image as picture, image::Handle, mouse_area,
        operation, row, slider, space, stack, text, tooltip,
    },
};
use image::{
    DynamicImage, GenericImageView, ImageDecoder, ImageReader, Rgb, RgbImage, RgbaImage,
    imageops::{self, FilterType},
    metadata::Orientation,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::io::{AsyncBufReadExt, BufReader};

/// Ground, text and accent of each theme: first the dark variant, then the light one.
const THEMES: [(&str, &str, [u32; 3], [u32; 3]); 6] = [
    (
        "sky",
        "하늘",
        [0x1e1e2e, 0xcdd6f4, 0x7fc8ff],
        [0xedf1f7, 0x2a3444, 0x1c62cf],
    ),
    (
        "ink",
        "먹",
        [0x1d1e20, 0xd9dadc, 0xe4e0d6],
        [0xf1f1ee, 0x2c2d2f, 0x46484c],
    ),
    (
        "pine",
        "솔",
        [0x17261f, 0xcfe3d6, 0x86d3a4],
        [0xeceee6, 0x33362f, 0x2f6b4f],
    ),
    (
        "jade",
        "옥",
        [0x13262b, 0xcde5ea, 0x66d3dc],
        [0xe8f1f3, 0x22393f, 0x0b6675],
    ),
    (
        "plum",
        "자두",
        [0x2b1b2c, 0xeedbec, 0xf3a0cd],
        [0xf6edf4, 0x432d40, 0xa22f6c],
    ),
    (
        "clay",
        "감",
        [0x2a1f1a, 0xf0dfd3, 0xffab74],
        [0xf7efe8, 0x44342b, 0xa4470d],
    ),
];
/// The installer ships the files of this theme.
const DEFAULT: &str = "ink";
const SOLIDS: [(&str, &str); 6] = [
    ("#1e1e2e", "짙은 남색"),
    ("#1f3a5f", "파랑"),
    ("#27504a", "초록"),
    ("#5a3550", "자주"),
    ("#6b4a2f", "갈색"),
    ("#4a4d57", "회색"),
];
const SYSTEM: &str = "/usr/share/backgrounds";
const KINDS: [&str; 13] = [
    "jpg", "jpeg", "png", "webp", "avif", "heic", "heif", "jxl", "bmp", "tif", "tiff", "gif", "svg",
];
/// The longest side asked of an external converter.
const LARGEST: u32 = 3840;
const INTERFACE: &str = "org.gnome.desktop.interface";
/// First line of every file this program generates.
const MARK: &str = "niri-desktop";

// ---- colours ------------------------------------------------------------------
fn color(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}
/// Every theme in both modes, for checks that hold for all of them.
#[cfg(test)]
pub fn variants() -> impl Iterator<Item = (&'static str, Color, Color, Color, bool)> {
    THEMES.iter().flat_map(|(name, _, dark, bright)| {
        [(dark, false), (bright, true)]
            .map(|(c, light)| (*name, color(c[0]), color(c[1]), color(c[2]), light))
    })
}
fn palette(i: usize, light: bool) -> [u32; 3] {
    let (_, _, dark, bright) = THEMES[i];
    if light { bright } else { dark }
}
fn theme_named(name: &str) -> Option<usize> {
    let name = match name {
        "night" | "cloud" => "sky",
        "paper" => "pine",
        name => name,
    };
    THEMES.iter().position(|t| t.0 == name)
}
/// Words of the `theme` command: a theme, light or dark, or both.
pub fn theme_words(words: &str) -> Option<(Option<usize>, Option<bool>)> {
    let mut wanted = (None, None);
    for word in words.split_whitespace() {
        match word {
            "light" => wanted.1 = Some(true),
            "dark" => wanted.1 = Some(false),
            name => wanted.0 = Some(theme_named(name)?),
        }
    }
    (wanted != (None, None)).then_some(wanted)
}
/// The names the `theme` command takes, with the current one marked.
pub fn theme_list() -> String {
    let current = saved_theme();
    let line = |(i, t): (usize, &(&str, &str, _, _))| {
        let mark = if i == current { "  *" } else { "" };
        format!("{}  {}{mark}", t.0, t.1)
    };
    THEMES
        .iter()
        .enumerate()
        .map(line)
        .collect::<Vec<_>>()
        .join("\n")
}
/// What stands behind white words while there is no picture, whatever the mode is.
pub fn night() -> Color {
    color(palette(saved_theme(), false)[0])
}
fn saved_theme() -> usize {
    let key = ipc::read("palette.json");
    // The Python shell kept the name in the first line of its style sheet.
    let css = fs::read_to_string(ipc::config().join("theme/colors.css")).unwrap_or_default();
    key.as_str()
        .or_else(|| css.split_whitespace().nth(1))
        .and_then(theme_named)
        .or_else(|| theme_named(DEFAULT))
        .unwrap_or(0)
}
fn mix(a: u32, b: u32, share: f64) -> u32 {
    [16, 8, 0].iter().fold(0, |all, shift| {
        let part = |c: u32| f64::from((c >> shift) & 255);
        let mixed = part(a) + (part(b) - part(a)) * share;
        all | (mixed.round() as u32) << shift
    })
}
/// What the other programs of the session read: niri's window borders, mako and swaylock.
fn theme_files([bg, text, accent]: [u32; 3], light: bool) -> [String; 3] {
    let pick = |dark, bright| if light { bright } else { dark };
    let strong = mix(text, pick(0xffffff, 0), 0.75);
    let well = if light {
        mix(bg, 0xffffff, 0.55)
    } else {
        mix(bg, text, 0.05)
    };
    let line = mix(bg, text, 0.22);
    let press = mix(bg, accent, 0.26);
    let warn = pick(0xf9a56b, 0xa8520a);
    let bad = pick(0xf38ba8, 0xb3261e);
    let borders = format!(
        "// {MARK}\nlayout {{\n    focus-ring {{\n        active-color \"#{accent:06x}\"\n        \
         inactive-color \"#{line:06x}\"\n    }}\n}}\n"
    );
    let mako = format!(
        "# {MARK}\nbackground-color=#{bg:06x}f5\ntext-color=#{text:06x}\nborder-color=#{line:06x}\n\
         progress-color=over #{press:06x}\n[urgency=critical]\nborder-color=#{warn:06x}\n"
    );
    let mut lock = format!(
        "# {MARK}\ncolor={bg:06x}\nfont=Noto Sans CJK KR\nindicator-radius=70\nindicator-thickness=6\n"
    );
    for (key, value) in [
        ("inside-color", well),
        ("ring-color", line),
        ("key-hl-color", accent),
        ("bs-hl-color", warn),
        ("text-color", strong),
    ] {
        lock += &format!("{key}={value:06x}\n");
    }
    lock += "line-color=00000000\nseparator-color=00000000\n";
    for (state, ring, words) in [
        ("ver", accent, strong),
        ("clear", line, strong),
        ("wrong", bad, bad),
    ] {
        lock += &format!(
            "inside-{state}-color={well:06x}\nring-{state}-color={ring:06x}\ntext-{state}-color={words:06x}\n"
        );
    }
    [borders, mako, lock]
}
/// A lock screen someone wrote by hand is theirs.
fn generated(text: &str) -> bool {
    let first = text.lines().next().unwrap_or_default();
    first.trim_start_matches('#').trim() == MARK || first.contains("niri_theme.py")
}
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(format!(".{}.new", std::process::id()));
    let part = PathBuf::from(part);
    fs::write(&part, bytes)
        .and_then(|()| fs::rename(&part, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
}
/// Older GTK apps follow a theme name instead of the colour scheme. Accent variants stay.
fn gtk_theme(look: &str, light: bool) -> Option<String> {
    let ours = look.starts_with("Yaru") || look.starts_with("Adwaita");
    let base = look.strip_suffix("-dark").unwrap_or(look);
    ours.then(|| format!("{base}{}", if light { "" } else { "-dark" }))
}
fn system_light() -> bool {
    !ipc::run("gsettings", &["get", INTERFACE, "color-scheme"]).contains("prefer-dark")
}
fn sync_gtk() {
    let light = system_light();
    let now = ipc::run("gsettings", &["get", INTERFACE, "gtk-theme"]);
    let now = now.trim_matches('\'');
    // Outside GNOME an untouched setting names Adwaita, although Ubuntu's apps are made for Yaru.
    let untouched = || {
        Path::new("/usr/share/themes/Yaru").is_dir()
            && ipc::run("dconf", &["read", "/org/gnome/desktop/interface/gtk-theme"]).is_empty()
    };
    let look = if now == "Adwaita" && untouched() {
        "Yaru"
    } else {
        now
    };
    if let Some(wanted) = gtk_theme(look, light).filter(|w| w != now) {
        ipc::run("gsettings", &["set", INTERFACE, "gtk-theme", &wanted]);
    }
}

// ---- what is saved --------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Knob {
    Zoom,
    Light,
    Blur,
    Colour,
}
const KNOBS: [(Knob, &str, &str, (f32, f32)); 4] = [
    (Knob::Zoom, "\u{f034b}", "확대", (1., 4.)),
    (Knob::Light, "\u{f00de}", "밝기", (0.3, 2.)),
    (Knob::Blur, g::BLUR, "흐림", (0., 1.)),
    (Knob::Colour, g::PALETTE, "색 진하기", (0., 2.)),
];
/// How one picture is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    fit: bool,
    x: f32,
    y: f32,
    zoom: f32,
    light: f32,
    blur: f32,
    colour: f32,
}
const PLAIN: Look = Look {
    fit: false,
    x: 0.5,
    y: 0.5,
    zoom: 1.,
    light: 1.,
    blur: 0.,
    colour: 1.,
};
impl Look {
    fn read(saved: &Value) -> Self {
        let get = |key: &str, plain: f32, (low, high): (f32, f32)| {
            saved[key]
                .as_f64()
                .map_or(plain, |v| (v as f32).clamp(low, high))
        };
        let knob = |i: usize, key, plain| get(key, plain, KNOBS[i].3);
        Self {
            fit: saved["fit"] == true,
            x: get("x", 0.5, (0., 1.)),
            y: get("y", 0.5, (0., 1.)),
            zoom: knob(0, "zoom", 1.),
            light: knob(1, "light", 1.),
            blur: knob(2, "blur", 0.),
            colour: knob(3, "colour", 1.),
        }
    }
    fn write(&self) -> Value {
        let round = |v: f32| (f64::from(v) * 1e4).round() / 1e4;
        json!({
            "fit": self.fit, "x": round(self.x), "y": round(self.y), "zoom": round(self.zoom),
            "light": round(self.light), "blur": round(self.blur), "colour": round(self.colour),
        })
    }
    fn knob(&mut self, knob: Knob) -> &mut f32 {
        match knob {
            Knob::Zoom => &mut self.zoom,
            Knob::Light => &mut self.light,
            Knob::Blur => &mut self.blur,
            Knob::Colour => &mut self.colour,
        }
    }
    /// Part of a photo that fills a view: left, top, width and height.
    fn cover(&self, photo: Size, view: Size) -> [f32; 4] {
        let scale = (view.width / photo.width).max(view.height / photo.height) * self.zoom;
        let w = photo.width.min(view.width / scale);
        let h = photo.height.min(view.height / scale);
        [
            (photo.width - w) * self.x,
            (photo.height - h) * self.y,
            w,
            h,
        ]
    }
    /// Move the photo by this many pixels of the view, starting from this look.
    fn dragged(self, photo: Size, view: Size, by: iced::Vector) -> Self {
        let [_, _, w, h] = self.cover(photo, view);
        let scale = view.width / w;
        let along = |at: f32, hidden: f32, by: f32| {
            let room = hidden * scale;
            if room > 1. {
                (at - by / room).clamp(0., 1.)
            } else {
                at
            }
        };
        Self {
            x: along(self.x, photo.width - w, by.x),
            y: along(self.y, photo.height - h, by.y),
            ..self
        }
    }
    /// Enlarge around a point of the view (0 to 1), so what is under the pointer stays there.
    fn zoomed(self, photo: Size, view: Size, steps: f32, at: Point) -> Self {
        let zoom = (self.zoom * 1.08_f32.powf(steps)).clamp(1., 4.);
        let next = Self { zoom, ..self };
        let [x, y, w, h] = self.cover(photo, view);
        let [_, _, nw, nh] = next.cover(photo, view);
        let keep = |old: f32, start: f32, size: f32, new: f32, whole: f32, at: f32| {
            let hidden = whole - new;
            if hidden > 0.5 {
                ((start + (size - new) * at) / hidden).clamp(0., 1.)
            } else {
                old
            }
        };
        Self {
            x: keep(self.x, x, w, nw, photo.width, at.x),
            y: keep(self.y, y, h, nh, photo.height, at.y),
            ..next
        }
    }
}
fn solid(path: &str) -> Option<Color> {
    let hex = path.strip_prefix('#').filter(|h| h.len() == 6)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(color)
}
fn of_kind(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| KINDS.contains(&s.to_lowercase().as_str()))
}
fn unescape(uri: &str) -> String {
    let (mut out, mut rest) = (vec![], uri.as_bytes());
    while let Some((&b, tail)) = rest.split_first() {
        let code = (b == b'%')
            .then(|| std::str::from_utf8(tail.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(b));
        rest = if code.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b.into())
        } else {
            uri += &format!("%{b:02X}")
        }
    }
    uri
}
const GNOME: &str = "org.gnome.desktop.background";
/// The picture GNOME shows, if it is one we can show as well.
fn gnome_picture(light: bool) -> Option<String> {
    let key = if light {
        "picture-uri"
    } else {
        "picture-uri-dark"
    };
    let uri = ipc::run("gsettings", &["get", GNOME, key]);
    let path = unescape(uri.trim_matches(['\'', '"']).strip_prefix("file://")?);
    // The portal keeps its copy without an extension.
    let known = of_kind(Path::new(&path))
        || head_of(&path).is_some_and(|head| is_picture(&head) || is_drawing(&head));
    (Path::new(&path).is_file() && known).then_some(path)
}
/// "Set as background" in the photo and file apps changes GNOME's wallpaper, through the
/// portal. Here this program draws it, so a picture chosen there has to be taken over.
pub fn elsewhere() -> impl Stream<Item = Message> {
    iced::stream::channel(2, async move |mut out| {
        // The portal copies every picture to this place. The settings do not change the second time.
        let copy = dirs::config_dir().unwrap_or_default().join("background");
        let stamp = |file: &Path| {
            let about = fs::metadata(file).ok()?;
            Some((about.modified().ok()?, about.len()))
        };
        let Ok(mut settings) = ipc::watcher("gsettings", &["monitor", GNOME]) else {
            return;
        };
        let mut lines = BufReader::new(settings.stdout.take().unwrap()).lines();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        let mut shown = blocking(gnome_shown).await.unwrap_or_default();
        let (mut last, mut due) = (stamp(&copy), false);
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => due |= line.starts_with("picture-uri"),
                    _ => return,
                },
                _ = tick.tick() => {
                    let now = stamp(&copy);
                    if now != last {
                        // Perhaps it is still being written.
                        (last, due) = (now, true);
                        continue;
                    }
                    if !std::mem::take(&mut due) {
                        continue;
                    }
                    let Some(now) = blocking(gnome_shown).await else { continue };
                    let light = blocking(system_light).await.unwrap_or_default();
                    let found = newly_shown(&shown, &now, light);
                    shown = now;
                    if let Some(path) = found
                        && out.send(Message::Style(Msg::Borrow(path))).await.is_err()
                    {
                        return;
                    }
                }
            }
        }
    })
}
/// GNOME's pictures for dark and light, and when each file was written.
type Shown = [Option<(String, Option<SystemTime>)>; 2];
fn gnome_shown() -> Shown {
    [false, true].map(|light| gnome_picture(light).map(|path| (path.clone(), changed(path))))
}
/// The picture that was chosen just now. Some programs set only the one for light.
fn newly_shown(old: &Shown, new: &Shown, light: bool) -> Option<String> {
    [usize::from(light), usize::from(!light)]
        .into_iter()
        .find(|&i| new[i].is_some() && new[i] != old[i])
        .and_then(|i| new[i].as_ref())
        .map(|(path, _)| path.clone())
}
fn name_of(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
}
fn reason(e: &io::Error) -> String {
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_owned()
}
fn unsaved(e: &io::Error) -> String {
    format!("저장하지 못했습니다: {}", reason(e))
}
fn unreadable(path: &str) -> String {
    format!("이 파일은 사진으로 열 수 없습니다: {}", name_of(path))
}
fn changed(path: impl AsRef<Path>) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

// ---- opening pictures --------------------------------------------------------------
fn mine() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join("backgrounds")
}
fn cache() -> PathBuf {
    dirs::cache_dir().unwrap_or_default().join("niri-wallpaper")
}
/// Added pictures, newest first, then the ones that came with the system.
fn listed(mine: &Path, system: &Path) -> Vec<String> {
    let inside = |folder: &Path| -> Vec<String> {
        let Ok(entries) = fs::read_dir(folder) else {
            return vec![];
        };
        entries
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| of_kind(p) && p.is_file())
            .filter_map(|p| p.into_os_string().into_string().ok())
            .collect()
    };
    let mut own = inside(mine);
    own.sort_by_cached_key(|p| std::cmp::Reverse(changed(p)));
    let mut shared = inside(system);
    shared.sort_by_cached_key(|p| p.to_lowercase());
    own.extend(shared);
    own
}
fn head_of(path: &str) -> Option<Vec<u8>> {
    let mut head = vec![];
    let file = File::open(path).ok()?;
    file.take(1024).read_to_end(&mut head).ok()?;
    Some(head)
}
/// Recognised by content, because the extension may be wrong or missing.
fn is_picture(head: &[u8]) -> bool {
    const PHONES: [&str; 9] = [
        "heic", "heix", "hevc", "heim", "heis", "mif1", "msf1", "avif", "avis",
    ];
    let brand = (head.get(4..8) == Some(b"ftyp"))
        .then(|| head.get(8..12))
        .flatten();
    image::guess_format(head).is_ok()
        || PHONES.iter().any(|b| brand == Some(b.as_bytes()))
        || head.starts_with(&[0xff, 0x0a])
        || head.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n")
}
/// SVG. It may begin with other lines.
fn is_drawing(head: &[u8]) -> bool {
    head.trim_ascii_start().starts_with(b"<") && head.windows(4).any(|part| part == b"<svg")
}
fn decode(path: &Path) -> Option<DynamicImage> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let turn = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut photo = DynamicImage::from_decoder(decoder).ok()?;
    photo.apply_orientation(turn);
    Some(photo)
}
/// HEIC, AVIF, JXL, TIFF, GIF and SVG go through whichever converter is installed.
fn convert(path: &str, longest: u32) -> Option<DynamicImage> {
    let head = head_of(path)?;
    let drawing = is_drawing(&head);
    if !is_picture(&head) && !drawing {
        return None;
    }
    let out = tempfile::Builder::new().suffix(".png").tempfile().ok()?;
    let to = out.path().to_str()?;
    let (uri, size) = (file_uri(path), longest.to_string());
    let fit = format!("{longest}x{longest}>");
    let bmp = format!("bmp:{to}");
    let tools: [&[&str]; 3] = [
        // By far the fastest, because the others can only write PNG: a second for a phone photo
        // instead of ten. The picture arrives on standard input, so its name is never taken for
        // an option. Phones use a larger range of colours, which would look pale as it is.
        &[
            "magick",
            "-[0]",
            "-auto-orient",
            "-resize",
            &fit,
            "-profile",
            "/usr/share/color/icc/colord/sRGB.icc",
            &bmp,
        ],
        &["gdk-pixbuf-thumbnailer", "-s", &size, &uri, to],
        &[
            "glycin-thumbnailer",
            "--input",
            &uri,
            "--output",
            to,
            "--size",
            &size,
        ],
    ];
    // It does not enlarge drawings.
    tools.iter().skip(drawing.into()).find_map(|tool| {
        let done = Command::new("timeout")
            .arg("40")
            .args(*tool)
            .stdin(File::open(path).ok()?)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        done.success().then(|| decode(out.path())).flatten()
    })
}
fn load(path: &str, longest: u32) -> Option<RgbImage> {
    let photo = decode(Path::new(path)).or_else(|| convert(path, longest))?;
    if !photo.color().has_alpha() {
        return Some(photo.into_rgb8());
    }
    // See-through parts show a dark ground.
    let photo = photo.into_rgba8();
    Some(RgbImage::from_fn(photo.width(), photo.height(), |x, y| {
        let [r, g, b, a] = photo.get_pixel(x, y).0.map(u32::from);
        let over = |c: u32, ground: u32| ((c * a + ground * (255 - a) + 127) / 255) as u8;
        Rgb([over(r, 0x1e), over(g, 0x1e), over(b, 0x2e)])
    }))
}

// ---- drawing pictures --------------------------------------------------------------
fn size_of(photo: &RgbImage) -> Size {
    Size::new(photo.width() as f32, photo.height() as f32)
}
fn scaled(photo: &RgbImage, part: [f32; 4], w: u32, h: u32, filter: FilterType) -> RgbImage {
    let [x, y, pw, ph] = part.map(|v| v.round() as u32);
    let (x, y) = (x.min(photo.width() - 1), y.min(photo.height() - 1));
    let (pw, ph) = (
        pw.clamp(1, photo.width() - x),
        ph.clamp(1, photo.height() - y),
    );
    let part = photo.view(x, y, pw, ph);
    if (pw, ph) == (w, h) {
        return part.to_image();
    }
    // Filters are slow on a full photo, so a plain average does the first step.
    if pw > w * 3 && ph > h * 3 {
        let half = imageops::thumbnail(&*part, w * 2, h * 2);
        return imageops::resize(&half, w, h, filter);
    }
    imageops::resize(&*part, w, h, filter)
}
fn blurred(photo: RgbImage, sigma: f32) -> RgbImage {
    match sigma {
        s if s < 0.3 => photo,
        s if s < 2. => imageops::blur(&photo, s),
        s => imageops::fast_blur(&photo, s),
    }
}
fn toned(photo: &mut RgbImage, colour: f32, light: f32) {
    if (colour, light) == (1., 1.) {
        return;
    }
    for Rgb(p) in photo.pixels_mut() {
        let [r, g, b] = p.map(f32::from);
        let grey = r * 0.299 + g * 0.587 + b * 0.114;
        *p = [r, g, b].map(|c| ((grey + (c - grey) * colour).clamp(0., 255.) * light) as u8);
    }
}
/// The edited picture, `w` by `h` pixels.
fn compose(photo: &RgbImage, look: &Look, w: u32, h: u32, filter: FilterType) -> RgbImage {
    let (w, h) = (w.max(1), h.max(1));
    let (size, view) = (size_of(photo), Size::new(w as f32, h as f32));
    let mut out = if look.fit {
        // The whole photo, on a dark and blurred copy of itself.
        let (sw, sh) = ((w / 8).max(1), (h / 8).max(1));
        let small = scaled(photo, PLAIN.cover(size, view), sw, sh, FilterType::Triangle);
        let mut back = blurred(small, (sh as f32 * 0.04).max(1.));
        toned(&mut back, 1., 0.55);
        let mut out = imageops::resize(&back, w, h, FilterType::CatmullRom);
        let s = (view.width / size.width).min(view.height / size.height);
        let fw = ((size.width * s).round() as u32).clamp(1, w);
        let fh = ((size.height * s).round() as u32).clamp(1, h);
        let whole = scaled(photo, [0., 0., size.width, size.height], fw, fh, filter);
        imageops::replace(
            &mut out,
            &whole,
            ((w - fw) / 2).into(),
            ((h - fh) / 2).into(),
        );
        out
    } else {
        scaled(photo, look.cover(size, view), w, h, filter)
    };
    out = blurred(out, look.blur * h as f32 * 0.03);
    toned(&mut out, look.colour, look.light);
    out
}
/// A strongly blurred picture has no detail to keep: a smaller one looks the same when stretched.
fn enough((w, h): (u32, u32), look: &Look) -> (u32, u32) {
    let part = (look.blur * h as f32 * 0.03 / 4.).clamp(1., 4.);
    (
        (w as f32 / part).ceil() as u32,
        (h as f32 / part).ceil() as u32,
    )
}
fn handle(photo: RgbImage) -> Handle {
    let photo = DynamicImage::ImageRgb8(photo).into_rgba8();
    Handle::from_rgba(photo.width(), photo.height(), photo.into_raw())
}
/// The renderer draws images with square corners only.
fn rounded(photo: RgbImage, radius: f32) -> Handle {
    let mut photo: RgbaImage = DynamicImage::ImageRgb8(photo).into_rgba8();
    let (w, h) = photo.dimensions();
    let edge = (radius.ceil() as u32).min(w / 2).min(h / 2);
    for y in 0..edge {
        for x in 0..edge {
            let far = (radius - x as f32 - 0.5).hypot(radius - y as f32 - 0.5);
            let alpha = ((radius + 0.5 - far).clamp(0., 1.) * 255.) as u8;
            for (x, y) in [
                (x, y),
                (w - 1 - x, y),
                (x, h - 1 - y),
                (w - 1 - x, h - 1 - y),
            ] {
                photo.get_pixel_mut(x, y).0[3] = alpha;
            }
        }
    }
    Handle::from_rgba(w, h, photo.into_raw())
}
fn key(path: &str, rest: impl Hash) -> String {
    let mut hash = DefaultHasher::new();
    (path, changed(path), rest).hash(&mut hash);
    format!("{:016x}", hash.finish())
}
const THUMB: (f32, f32) = (127., 79.);
fn thumbnail(path: &str, density: f32) -> Option<Handle> {
    let (w, h) = (
        (THUMB.0 * density).round() as u32,
        (THUMB.1 * density).round() as u32,
    );
    let kept = cache().join(format!("{}.png", key(path, (w, h))));
    let small = match decode(&kept) {
        Some(small) => small.into_rgb8(),
        None => {
            let small = compose(&load(path, 640)?, &PLAIN, w, h, FilterType::Triangle);
            let mut png = vec![];
            if small
                .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
                .is_ok()
            {
                let _ = replace(&kept, &png);
            }
            small
        }
    };
    Some(rounded(small, 7. * density))
}

/// The wallpaper for one monitor size.
#[derive(Debug, Clone)]
pub struct Made {
    pixels: (u32, u32),
    image: Handle,
    /// Where it is stored for the next login, and whether it already is.
    file: PathBuf,
    kept: bool,
}
fn screens() -> PathBuf {
    cache().join("screen")
}
/// A finished wallpaper: the pixels, then width and height.
fn read_screen(file: &Path) -> Option<Handle> {
    let mut pixels = fs::read(file).ok()?;
    let size = pixels.split_off(pixels.len().checked_sub(8)?);
    let (w, h) = size.split_at(4);
    let (w, h) = (
        u32::from_le_bytes(w.try_into().ok()?),
        u32::from_le_bytes(h.try_into().ok()?),
    );
    (w > 0 && pixels.len() as u64 == u64::from(w) * u64::from(h) * 4)
        .then(|| Handle::from_rgba(w, h, pixels))
}
fn write_screen(made: &Made) -> io::Result<()> {
    let Handle::Rgba {
        width,
        height,
        pixels,
        ..
    } = &made.image
    else {
        return Ok(());
    };
    let size = [width.to_le_bytes(), height.to_le_bytes()].concat();
    replace(&made.file, &[pixels.as_ref(), &size].concat())
}
/// The four most recent wallpapers stay, so logging in or reconnecting needs no decoding.
fn tidy(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut whole = vec![];
    for path in entries.filter_map(|e| Some(e.ok()?.path())) {
        let at = changed(&path);
        if path.extension().is_some_and(|s| s == "raw") {
            whole.push((at, path));
        } else if at.is_some_and(|t| t.elapsed().is_ok_and(|t| t.as_secs() > 120)) {
            let _ = fs::remove_file(path);
        }
    }
    whole.sort_by(|a, b| b.cmp(a));
    for (_, old) in whole.into_iter().skip(4) {
        let _ = fs::remove_file(old);
    }
}
fn paint(
    path: &str,
    look: &Look,
    sizes: &[(u32, u32)],
    photo: Option<Arc<RgbImage>>,
) -> Option<Vec<Made>> {
    let mut photo = photo;
    let mut made = vec![];
    for &pixels in sizes {
        let saved = look.write().to_string();
        let file = screens().join(format!("{}.raw", key(path, (saved, pixels))));
        if let Some(image) = read_screen(&file) {
            if let Ok(f) = File::open(&file) {
                let _ = f.set_modified(SystemTime::now());
            }
            made.push(Made {
                pixels,
                image,
                file,
                kept: true,
            });
            continue;
        }
        if photo.is_none() {
            photo = Some(Arc::new(load(path, LARGEST.max(pixels.0).max(pixels.1))?));
        }
        let (w, h) = enough(pixels, look);
        made.push(Made {
            pixels,
            image: handle(compose(photo.as_ref()?, look, w, h, FilterType::Lanczos3)),
            file,
            kept: false,
        });
    }
    Some(made)
}

// ---- adding and removing -----------------------------------------------------------
#[derive(Debug, Clone, Default)]
pub struct Taken {
    /// Where they are now. The last one becomes the wallpaper.
    all: Vec<String>,
    error: Option<String>,
}
/// The same picture, if it has been added before.
fn twin_of(from: &Path, folder: &Path) -> Option<String> {
    let size = fs::metadata(from).ok()?.len();
    let mut alike = fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|p| of_kind(p) && fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == size))
        .peekable();
    alike.peek()?;
    let wanted = fs::read(from).ok()?;
    let twin = alike.find(|p| fs::read(p).is_ok_and(|other| other == wanted))?;
    twin.into_os_string().into_string().ok()
}
/// Copy photos into the personal folder, so they stay when the original is moved or deleted.
fn take(paths: &[String], folder: &Path, system: &Path, opens: impl Fn(&str) -> bool) -> Taken {
    let mut taken = Taken::default();
    let real = |p: &Path| p.canonicalize().unwrap_or(p.to_owned());
    for path in paths {
        let from = Path::new(path);
        if !opens(path) {
            taken.error = Some(unreadable(path));
            continue;
        }
        let home = real(from).parent().map(Path::to_owned);
        if home.is_some_and(|h| h == real(folder) || h == real(system)) {
            taken.all.push(path.clone());
            continue;
        }
        if let Some(twin) = twin_of(from, folder) {
            taken.all.push(twin);
            continue;
        }
        // The list shows pictures by their extension.
        let (stem, end) = match (from.file_stem(), from.extension()) {
            (Some(stem), Some(end)) if of_kind(from) => (
                stem.to_string_lossy().into_owned(),
                end.to_string_lossy().into_owned(),
            ),
            _ => {
                let drawing = head_of(path).is_some_and(|head| is_drawing(&head));
                let end = if drawing { "svg" } else { "jpg" };
                (name_of(path).to_owned(), end.into())
            }
        };
        let to = (1..)
            .map(|n| match n {
                1 => folder.join(format!("{stem}.{end}")),
                n => folder.join(format!("{stem} {n}.{end}")),
            })
            .find(|p| !p.exists())
            .unwrap();
        let part = PathBuf::from(format!("{}.new", to.display()));
        let copied = fs::create_dir_all(folder)
            .and_then(|()| {
                // Not fs::copy: a read-only original must not make a read-only copy.
                io::copy(&mut File::open(from)?, &mut File::create(&part)?)
            })
            .and_then(|_| fs::rename(&part, &to));
        if let Err(e) = copied {
            let _ = fs::remove_file(&part);
            taken.error = Some(unsaved(&e));
            break;
        }
        taken.all.push(to.to_string_lossy().into_owned());
    }
    taken
}
async fn zenity(args: Vec<String>) -> String {
    tokio::process::Command::new("zenity")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_owned())
        .unwrap_or_default()
}
/// "rgb(31,58,95)" from the colour dialog.
fn chosen_colour(words: &str) -> Option<String> {
    let inside = words.split_once('(')?.1.split_once(')')?.0;
    let parts: Vec<u8> = inside
        .split(',')
        .take(3)
        .map_while(|n| Some(n.trim().parse::<f32>().ok()?.round() as u8))
        .collect();
    let [r, g, b] = parts[..] else { return None };
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}
fn run<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) -> Msg + Send + 'static,
) -> Task<Message> {
    Task::perform(blocking(work), |result| match result {
        Some(result) => Message::Style(done(result)),
        None => Message::Idle,
    })
}
/// Longer than a double click, shorter than the way to the next picture.
const RESTING: u64 = 600;
fn bring(wish: u64, paths: Vec<String>) -> Task<Message> {
    run(
        move || {
            let opens = |p: &str| load(p, 640).is_some();
            take(&paths, &mine(), Path::new(SYSTEM), opens)
        },
        move |taken| Msg::Taken(wish, taken),
    )
}
fn after(ms: u64, msg: Msg) -> Task<Message> {
    Task::perform(tokio::time::sleep(Duration::from_millis(ms)), move |()| {
        Message::Style(msg)
    })
}

// ---- state ----------------------------------------------------------------------
#[derive(Debug, Clone)]
pub enum Msg {
    Palette(usize),
    Light(bool),
    /// Ask for pictures or a colour in a dialog.
    Add,
    Ask,
    Added(Vec<String>),
    /// Another program has set this as GNOME's wallpaper.
    Borrow(String),
    Asked(Option<String>),
    Taken(u64, Taken),
    Choose(String),
    /// The chosen picture: a reduced copy for the preview, and the whole of it.
    Opened(String, Option<(Arc<RgbImage>, Arc<RgbImage>)>),
    Source(String, Option<Arc<RgbImage>>),
    Listed(Vec<String>, Option<String>),
    Thumbs(Vec<(String, Option<Handle>)>),
    Set(Knob, f32),
    Drag(f32, f32),
    Zoom(f32, f32, f32),
    Fit(bool),
    Reset,
    Viewed(Handle),
    Settle(u64),
    /// Errors, and when the file was written.
    Saved(Option<String>, Option<SystemTime>),
    Published(Option<String>, Option<SystemTime>),
    Painted(String, Option<Vec<Made>>),
    Remove(String),
    Removed(String, Result<(), String>),
    Unhide,
    Rested,
}
/// The monitor being decorated, as the preview shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub size: (u32, u32),
    /// Physical pixels in one pixel of the editor.
    pub density: f32,
    /// x, y, width and height of the bar and the dock.
    pub bars: [[f32; 4]; 2],
}
struct Shot {
    path: String,
    image: Option<Handle>,
}
/// Exists only while the editor is open, so closing it frees every picture in it.
#[derive(Default)]
struct Editor {
    shots: Vec<Shot>,
    /// Scale of the monitor the thumbnails were made for.
    density: f32,
    filling: Option<task::Handle>,
    source: Option<Arc<RgbImage>>,
    view: Option<Handle>,
    drawing: bool,
    stale: bool,
    /// GNOME's own wallpaper must not be thrown away.
    gnome: Option<String>,
    /// For a moment after a removal, so a double click does not take the next picture too.
    resting: bool,
}
pub struct Style {
    pub theme: Theme,
    pub light: bool,
    /// Set by the owner of the surfaces before the editor opens and when its monitor changes.
    pub screen: Screen,
    index: usize,
    now: String,
    looks: BTreeMap<String, Look>,
    /// Pictures of the system that the user does not want to see in the list.
    hidden: BTreeSet<String>,
    /// Modification times of settings.json and palette.json as last read or written here.
    seen: [Option<SystemTime>; 2],
    images: Vec<Made>,
    sizes: Vec<(u32, u32)>,
    started: bool,
    busy: bool,
    again: bool,
    serial: u64,
    unsaved: bool,
    saving: bool,
    save_again: bool,
    /// Theme choices on their way to the disk.
    publishing: usize,
    pending: Option<String>,
    /// Counts what the user has asked for, so the newest wins.
    wish: u64,
    dialog: bool,
    error: Option<String>,
    editor: Option<Editor>,
}
/// What the button on a picture does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    Bin,
    Hide,
}
/// Only pictures added by the user can be thrown away, and not the one GNOME shows. Those of
/// the system belong to all users, so they only leave the list.
fn fate(path: &str, mine: &Path, gnome: Option<&str>) -> Option<Fate> {
    let folder = Path::new(path).parent()?;
    if folder == mine && gnome != Some(path) {
        Some(Fate::Bin)
    } else {
        (folder == mine || folder == Path::new(SYSTEM)).then_some(Fate::Hide)
    }
}
const FILES: [&str; 2] = ["wallpaper/settings.json", "palette.json"];
/// The theme files should show this theme and mode, whichever thread gets to write them.
static WANTED: Mutex<(usize, bool)> = Mutex::new((0, false));
/// Bring the files of other programs in line with the theme. Unchanged ones are left alone.
/// Not for the UI thread: on a busy disk a rename can take seconds.
fn publish(choice: bool) -> Option<String> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock();
    let (index, light) = *WANTED.lock().ok()?;
    let config = ipc::config();
    let lock = config.with_file_name("swaylock").join("config");
    let mut error = None;
    if choice {
        let name = json!(THEMES[index].0).to_string();
        error = ipc::store(FILES[1], name.as_bytes()).err();
    }
    let [borders, mako, screen] = theme_files(palette(index, light), light);
    for (path, text) in [
        (config.join("theme/colors.kdl"), borders),
        (config.join("theme/mako"), mako),
        (lock.clone(), screen),
    ] {
        let old = fs::read_to_string(&path);
        let foreign = path == lock
            && match &old {
                Ok(old) => !generated(old),
                Err(e) => e.kind() != io::ErrorKind::NotFound,
            };
        if foreign || old.is_ok_and(|old| old == text) {
            continue;
        }
        match replace(&path, text.as_bytes()) {
            Err(e) => error = Some(e),
            Ok(()) if path.ends_with("mako") => ipc::spawn("makoctl", &["reload"]),
            Ok(()) => {}
        }
    }
    error.map(|e| unsaved(&e))
}
type Wall<T> = (T, BTreeMap<String, Look>, BTreeSet<String>);
fn saved_wall() -> Wall<Option<String>> {
    let saved = ipc::read(FILES[0]);
    let looks = saved["looks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(path, look)| (path.clone(), Look::read(look)))
        .collect();
    let now = saved["now"]
        .as_str()
        .filter(|now| solid(now).is_some() || Path::new(now).is_file());
    let hidden = saved["hidden"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|path| Some(path.as_str()?.to_owned()))
        .collect();
    (now.map(Into::into), looks, hidden)
}
/// Photos are large and short-lived. Left alone, glibc learns to keep such blocks for reuse
/// after the first one is freed; with a fixed limit they always go back to the system.
fn return_large_blocks() {
    unsafe extern "C" {
        fn mallopt(parameter: i32, value: i32) -> i32;
    }
    const M_MMAP_THRESHOLD: i32 = -3;
    // SAFETY: changes one allocator setting and touches no memory of ours.
    unsafe {
        mallopt(M_MMAP_THRESHOLD, 1 << 20);
    }
}
fn theme(index: usize, light: bool) -> Theme {
    let [bg, fg, accent] = palette(index, light);
    Theme::custom(
        THEMES[index].0,
        Palette {
            background: color(bg),
            text: color(fg),
            primary: color(accent),
            ..if light { Palette::LIGHT } else { Palette::DARK }
        },
    )
}
/// The theme as it is saved, for a program beside the shell.
pub fn theme_now() -> Theme {
    return_large_blocks();
    theme(saved_theme(), system_light())
}
/// The chosen wallpaper from the saved settings or from GNOME.
fn wall(light: bool) -> Wall<String> {
    let (now, looks, hidden) = saved_wall();
    // Borrowed from GNOME until something is chosen here, and not saved before that.
    let now = now
        .or_else(|| gnome_picture(light))
        .or_else(|| gnome_picture(true))
        .unwrap_or_else(|| SOLIDS[0].0.into());
    (now, looks, hidden)
}
/// The wallpaper for a monitor of this size as plain pixels, with its own width and height.
pub fn still(size: (u32, u32)) -> Option<(impl AsRef<[u8]>, u32, u32)> {
    let (now, looks, _) = wall(system_light());
    if let Some(color) = solid(&now) {
        let one = Handle::from_rgba(1, 1, color.into_rgba8().to_vec());
        return pixels_of(one);
    }
    let look = looks.get(&now).copied().unwrap_or(PLAIN);
    let made = paint(&now, &look, &[size], None)?.pop()?;
    if !made.kept {
        let _ = write_screen(&made);
    }
    pixels_of(made.image)
}
fn pixels_of(image: Handle) -> Option<(impl AsRef<[u8]>, u32, u32)> {
    match image {
        Handle::Rgba {
            width,
            height,
            pixels,
            ..
        } => Some((pixels, width, height)),
        _ => None,
    }
}
impl Style {
    pub fn new() -> Self {
        return_large_blocks();
        let light = system_light();
        let (now, looks, hidden) = wall(light);
        let mut s = Self {
            theme: Theme::Dark,
            index: saved_theme(),
            light,
            screen: Screen {
                size: (1920, 1080),
                density: 1.,
                bars: [[0.; 4]; 2],
            },
            now,
            looks,
            hidden,
            seen: FILES.map(|f| changed(ipc::config().join(f))),
            images: vec![],
            sizes: vec![],
            started: false,
            busy: false,
            again: false,
            serial: 0,
            unsaved: false,
            saving: false,
            save_again: false,
            publishing: 0,
            pending: None,
            wish: 0,
            dialog: false,
            error: None,
            editor: None,
        };
        s.recolor(false);
        s
    }
    pub fn recolor(&mut self, save: bool) {
        self.theme = theme(self.index, self.light);
        *WANTED.lock().unwrap() = (self.index, self.light);
        if save {
            self.follow();
        }
    }
    /// Let the rest of the session follow the theme and mode.
    fn follow(&self) {
        std::thread::spawn(|| {
            publish(false);
            sync_gtk();
        });
    }
    /// Apply the words of the `theme` command.
    pub fn wear(&mut self, words: &str) -> Task<Message> {
        let (index, light) = theme_words(words).unwrap_or_default();
        Task::batch([
            index.map_or(Task::none(), |i| self.update(Msg::Palette(i))),
            light.map_or(Task::none(), |l| self.update(Msg::Light(l))),
        ])
    }
    /// A dialog is open, and the editor must stay below it.
    pub fn aside(&self) -> bool {
        self.dialog
    }
    fn look(&self) -> Look {
        self.looks.get(&self.now).copied().unwrap_or(PLAIN)
    }
    /// Write the choices, one write after the other and away from the UI thread.
    fn save(&mut self) -> Task<Message> {
        self.unsaved = false;
        if std::mem::replace(&mut self.saving, true) {
            self.save_again = true;
            return Task::none();
        }
        let looks: serde_json::Map<_, _> = self
            .looks
            .iter()
            .filter(|(_, look)| **look != PLAIN)
            .map(|(path, look)| (path.clone(), look.write()))
            .collect();
        let text = json!({"now": self.now, "looks": looks, "hidden": self.hidden}).to_string();
        run(
            move || {
                let file = ipc::config().join(FILES[0]);
                if fs::read(&file).is_ok_and(|old| serde_json::from_slice::<Value>(&old).is_err()) {
                    ipc::set_aside(&file);
                }
                let done = ipc::store(FILES[0], text.as_bytes());
                (done.err(), changed(ipc::config().join(FILES[0])))
            },
            |(error, at)| Msg::Saved(error.map(|e| unsaved(&e)), at),
        )
    }
    /// Another session of the same user may have chosen something else.
    pub fn sync(&mut self) -> Task<Message> {
        if self.saving || self.publishing > 0 {
            return Task::none();
        }
        let now = FILES.map(|f| changed(ipc::config().join(f)));
        let old = std::mem::replace(&mut self.seen, now);
        if old[1] != now[1] {
            self.index = saved_theme();
            self.recolor(false);
            ipc::spawn("makoctl", &["reload"]);
        }
        if old[0] == now[0] || self.unsaved || self.pending.is_some() {
            return Task::none();
        }
        let before = (self.now.clone(), self.look());
        let (chosen, looks, hidden) = saved_wall();
        self.looks = looks;
        self.hidden = hidden;
        self.now = chosen.unwrap_or(self.now.clone());
        if before == (self.now.clone(), self.look()) {
            return Task::none();
        }
        if before.0 == self.now {
            return Task::batch([self.draw(), self.paint(None)]);
        }
        if let Some(editor) = &mut self.editor {
            editor.source = None;
        }
        Task::batch([self.open_source(), self.paint(None)])
    }
    /// Prepare the picture for these monitors, in physical pixels.
    pub fn render(&mut self, sizes: &[(u32, u32)]) -> Task<Message> {
        if !self.started {
            // Light or dark may have been changed while this desktop was not running.
            self.started = true;
            self.follow();
        }
        self.sizes = sizes.to_vec();
        self.sizes.sort_unstable();
        self.sizes.dedup();
        let density = self.screen.density;
        let list = match &mut self.editor {
            Some(editor) if editor.density != density => {
                editor.density = density;
                editor.shots.iter_mut().for_each(|s| s.image = None);
                self.list()
            }
            _ => Task::none(),
        };
        Task::batch([self.draw(), self.paint(None), list])
    }
    fn paint(&mut self, photo: Option<Arc<RgbImage>>) -> Task<Message> {
        if solid(&self.now).is_some() {
            self.images.clear();
            return Task::none();
        }
        if self.sizes.is_empty() {
            return Task::none();
        }
        // One at a time: each holds a whole photo in memory.
        if self.busy {
            self.again = true;
            return Task::none();
        }
        self.busy = true;
        let (path, look, sizes) = (self.now.clone(), self.look(), self.sizes.clone());
        let name = path.clone();
        run(
            move || paint(&path, &look, &sizes, photo),
            |made| Msg::Painted(name, made),
        )
    }
    /// Store finished wallpapers, except while the editor is still changing them.
    fn stash(&mut self) {
        if self.editor.is_some() {
            return;
        }
        let fresh: Vec<_> = self.images.iter_mut().filter(|m| !m.kept).collect();
        if fresh.is_empty() {
            return;
        }
        let fresh: Vec<_> = fresh
            .into_iter()
            .map(|m| {
                m.kept = true;
                m.clone()
            })
            .collect();
        std::thread::spawn(move || {
            for made in fresh {
                let _ = write_screen(&made);
            }
            tidy(&screens());
        });
    }
    // ---- editor -------------------------------------------------------------------
    /// The editor is about to be shown.
    pub fn open(&mut self) -> Task<Message> {
        self.error = None;
        self.editor = Some(Editor {
            density: self.screen.density,
            ..Default::default()
        });
        Task::batch([self.list(), self.open_source()])
    }
    /// The editor has gone.
    pub fn close(&mut self) {
        // The last change is saved by its own timer.
        self.editor = None;
        self.stash();
    }
    fn list(&self) -> Task<Message> {
        let light = self.light;
        Task::perform(
            blocking(move || (listed(&mine(), Path::new(SYSTEM)), gnome_picture(light))),
            |found| {
                let (pictures, gnome) = found.unwrap_or_default();
                Message::Style(Msg::Listed(pictures, gnome))
            },
        )
    }
    /// Enough detail for the preview at the highest zoom.
    fn reduced(&self) -> u32 {
        (BOX.0 * self.screen.density * 4.).clamp(1200., 3000.) as u32
    }
    fn open_source(&self) -> Task<Message> {
        if self.editor.is_none() || solid(&self.now).is_some() {
            return Task::none();
        }
        let (path, most) = (self.now.clone(), self.reduced());
        let name = path.clone();
        run(
            move || load(&path, most).map(|photo| Arc::new(reduce(&photo, most))),
            |small| Msg::Source(name, small),
        )
    }
    fn view_size(&self) -> Size {
        preview_size(self.screen.size)
    }
    /// Redraw the preview. Changes that arrive meanwhile are caught up with once.
    fn draw(&mut self) -> Task<Message> {
        let (look, size, density) = (self.look(), self.view_size(), self.screen.density);
        let Some(editor) = &mut self.editor else {
            return Task::none();
        };
        let Some(source) = editor.source.clone() else {
            return Task::none();
        };
        if editor.drawing {
            editor.stale = true;
            return Task::none();
        }
        editor.drawing = true;
        let pixels = |v: f32| (v * density).round() as u32;
        let (w, h) = (pixels(size.width), pixels(size.height));
        run(
            move || {
                rounded(
                    compose(&source, &look, w, h, FilterType::Triangle),
                    ui::ITEM * density,
                )
            },
            Msg::Viewed,
        )
    }
    fn change(&mut self, edit: impl FnOnce(Look) -> Look) -> Task<Message> {
        if solid(&self.now).is_some() {
            return Task::none();
        }
        let (old, new) = (self.look(), edit(self.look()));
        if old == new {
            return Task::none();
        }
        self.error = None;
        self.looks.insert(self.now.clone(), new);
        self.unsaved = true;
        self.serial += 1;
        // The real wallpaper follows when the hand rests.
        Task::batch([self.draw(), after(120, Msg::Settle(self.serial))])
    }
    fn choose(&mut self, what: String) -> Task<Message> {
        if solid(&what).is_some() {
            self.pending = None;
            self.now = what;
            self.images.clear();
            if let Some(editor) = &mut self.editor {
                (editor.source, editor.view) = (None, None);
            }
            return self.save();
        }
        self.pending = Some(what.clone());
        let most = self.reduced();
        let name = what.clone();
        run(
            move || {
                let photo = load(&what, LARGEST)?;
                Some((Arc::new(reduce(&photo, most)), Arc::new(photo)))
            },
            |photo| Msg::Opened(name, photo),
        )
    }
    fn fill_gallery(&mut self, pictures: Vec<String>) -> Task<Message> {
        let density = self.screen.density;
        let Some(editor) = &mut self.editor else {
            return Task::none();
        };
        let mut old: BTreeMap<_, _> = editor.shots.drain(..).map(|s| (s.path, s.image)).collect();
        editor.shots = pictures
            .into_iter()
            .map(|path| Shot {
                image: old.remove(&path).flatten(),
                path,
            })
            .collect();
        let missing: Vec<_> = editor
            .shots
            .iter()
            .filter(|s| s.image.is_none())
            .map(|s| s.path.clone())
            .collect();
        let thumbs = stream::iter(missing)
            .map(move |path| async move {
                let name = path.clone();
                let image = blocking(move || thumbnail(&path, density)).await.flatten();
                (name, image)
            })
            .buffered(3)
            // Ready ones arrive together instead of one redraw each.
            .ready_chunks(10);
        let (task, filling) =
            Task::run(thumbs, |found| Message::Style(Msg::Thumbs(found))).abortable();
        editor.filling = Some(filling.abort_on_drop());
        task
    }
    fn ask(&mut self, args: Vec<String>, done: fn(String) -> Msg) -> Task<Message> {
        if std::mem::replace(&mut self.dialog, true) {
            return Task::none();
        }
        self.error = None;
        Task::perform(zenity(args), move |words| Message::Style(done(words)))
    }
    pub fn update(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Palette(i) => {
                self.index = i.min(THEMES.len() - 1);
                self.error = None;
                self.recolor(false);
                self.publishing += 1;
                return run(
                    || (publish(true), changed(ipc::config().join(FILES[1]))),
                    |(error, at)| Msg::Published(error, at),
                );
            }
            Msg::Light(light) => {
                // The change comes back as Message::Light; drawing it now only hides the wait.
                self.light = light;
                self.recolor(false);
                let scheme = if light { "prefer-light" } else { "prefer-dark" };
                ipc::spawn("gsettings", &["set", INTERFACE, "color-scheme", scheme]);
            }
            Msg::Add => {
                let any: Vec<_> = KINDS
                    .iter()
                    .flat_map(|k| [format!("*.{k}"), format!("*.{}", k.to_uppercase())])
                    .collect();
                let start = dirs::picture_dir()
                    .filter(|p| p.is_dir())
                    .or_else(dirs::home_dir)
                    .unwrap_or_default();
                let args = vec![
                    "--file-selection".into(),
                    "--multiple".into(),
                    "--separator=\n".into(),
                    "--title=배경으로 쓸 사진 고르기".into(),
                    format!("--filename={}/", start.display()),
                    format!("--file-filter=사진 | {}", any.join(" ")),
                ];
                return self.ask(args, |words| {
                    Msg::Added(words.lines().map(Into::into).collect())
                });
            }
            Msg::Ask => {
                let mut args = vec!["--color-selection".into(), "--title=배경 색 고르기".into()];
                if solid(&self.now).is_some() {
                    args.push(format!("--color={}", self.now))
                }
                return self.ask(args, |words| Msg::Asked(chosen_colour(&words)));
            }
            Msg::Asked(colour) => {
                self.dialog = false;
                if let Some(colour) = colour {
                    self.wish += 1;
                    return self.choose(colour);
                }
            }
            Msg::Added(paths) => {
                self.dialog = false;
                if !paths.is_empty() {
                    self.wish += 1;
                    return bring(self.wish, paths);
                }
            }
            Msg::Borrow(path) => {
                self.wish += 1;
                return bring(self.wish, vec![path]);
            }
            Msg::Taken(wish, taken) => {
                // Before the list is read: whoever adds a picture wants to see it again.
                for path in &taken.all {
                    self.hidden.remove(path);
                }
                // Large ones take a while. Meanwhile another one may have been chosen.
                let last = taken.all.last().filter(|_| wish == self.wish).cloned();
                let chosen = last.map_or(Task::none(), |last| self.choose(last));
                self.error = taken.error;
                let list = if self.editor.is_some() {
                    let top = operation::AbsoluteOffset { x: 0., y: 0. };
                    Task::batch([self.list(), operation::scroll_to(GALLERY, top)])
                } else {
                    Task::none()
                };
                return Task::batch([chosen, list]);
            }
            Msg::Choose(what) => {
                self.error = None;
                self.wish += 1;
                return self.choose(what);
            }
            Msg::Opened(path, photo) if self.pending.as_ref() == Some(&path) => {
                self.pending = None;
                let Some((small, whole)) = photo else {
                    self.error = Some(unreadable(&path));
                    if let Some(editor) = &mut self.editor {
                        editor.shots.retain(|s| s.path != path)
                    }
                    return Task::none();
                };
                self.hidden.remove(&path);
                self.now = path;
                if let Some(editor) = &mut self.editor {
                    editor.source = Some(small)
                }
                return Task::batch([self.save(), self.draw(), self.paint(Some(whole))]);
            }
            Msg::Source(path, small) if path == self.now => {
                if small.is_none() {
                    self.error = Some(unreadable(&path))
                }
                if let Some(editor) = &mut self.editor {
                    editor.source = small
                }
                return self.draw();
            }
            Msg::Listed(mut pictures, gnome) => {
                pictures.retain(|path| !self.hidden.contains(path));
                // A picture from elsewhere that is in use belongs in the list as well.
                if solid(&self.now).is_none() && !pictures.contains(&self.now) {
                    pictures.insert(0, self.now.clone())
                }
                if let Some(editor) = &mut self.editor {
                    editor.gnome = gnome
                }
                return self.fill_gallery(pictures);
            }
            Msg::Thumbs(found) => {
                if let Some(editor) = &mut self.editor {
                    for (path, image) in found {
                        match image {
                            Some(_) => {
                                if let Some(s) = editor.shots.iter_mut().find(|s| s.path == path) {
                                    s.image = image
                                }
                            }
                            // Files that do not open have no place in the list.
                            None => editor.shots.retain(|s| s.path != path),
                        }
                    }
                }
            }
            Msg::Set(knob, value) => {
                return self.change(|mut look| {
                    *look.knob(knob) = value;
                    look
                });
            }
            Msg::Drag(x, y) => return self.change(|look| Look { x, y, ..look }),
            Msg::Zoom(steps, x, y) => {
                let view = self.view_size();
                let Some(photo) = self.editor.as_ref().and_then(|e| e.source.as_deref()) else {
                    return Task::none();
                };
                let photo = size_of(photo);
                return self.change(|look| look.zoomed(photo, view, steps, Point::new(x, y)));
            }
            Msg::Fit(fit) => return self.change(|look| Look { fit, ..look }),
            Msg::Reset => return self.change(|_| PLAIN),
            Msg::Viewed(view) => {
                if let Some(editor) = &mut self.editor {
                    editor.drawing = false;
                    if editor.source.is_some() {
                        editor.view = Some(view)
                    }
                    if std::mem::take(&mut editor.stale) {
                        return self.draw();
                    }
                }
            }
            Msg::Settle(serial) if serial == self.serial => {
                let save = if self.unsaved {
                    self.save()
                } else {
                    Task::none()
                };
                return Task::batch([save, self.paint(None)]);
            }
            Msg::Saved(error, at) => {
                self.saving = false;
                self.seen[0] = at;
                if error.is_some() {
                    self.error = error
                }
                if std::mem::take(&mut self.save_again) {
                    return self.save();
                }
            }
            Msg::Published(error, at) => {
                self.publishing -= 1;
                self.seen[1] = at;
                if error.is_some() {
                    self.error = error
                }
            }
            Msg::Painted(path, made) => {
                self.busy = false;
                if let Some(made) = made.filter(|_| path == self.now) {
                    self.images = made;
                    self.stash();
                }
                if std::mem::take(&mut self.again) {
                    return self.paint(None);
                }
            }
            Msg::Remove(path) => {
                // While another picture is opening it is unclear which one is in use, and right
                // after a removal the next picture has moved under the pointer.
                let fate = self.fate(&path);
                let Some(editor) = &mut self.editor else {
                    return Task::none();
                };
                let Some(fate) = fate.filter(|_| !editor.resting && self.pending.is_none()) else {
                    return Task::none();
                };
                editor.resting = true;
                self.error = None;
                if fate == Fate::Hide {
                    self.hidden.insert(path.clone());
                    return Task::batch([after(RESTING, Msg::Rested), self.part_with(&path)]);
                }
                let name = path.clone();
                return run(
                    move || {
                        let out = Command::new("gio")
                            .args(["trash", "--", &path])
                            .output()
                            .map_err(|e| reason(&e))?;
                        let words = String::from_utf8_lossy(&out.stderr);
                        let last = words.trim().rsplit(": ").next().unwrap_or_default();
                        out.status.success().then_some(()).ok_or(last.to_owned())
                    },
                    |done| Msg::Removed(name, done),
                );
            }
            Msg::Removed(path, done) => {
                let rest = after(RESTING, Msg::Rested);
                // Gone already is as good.
                if let Err(e) = done
                    && Path::new(&path).exists()
                {
                    self.error = Some(format!("지우지 못했습니다: {e}"));
                    return rest;
                }
                self.looks.remove(&path);
                return Task::batch([rest, self.part_with(&path)]);
            }
            Msg::Unhide => {
                self.hidden.clear();
                return Task::batch([self.save(), self.list()]);
            }
            Msg::Rested => {
                if let Some(editor) = &mut self.editor {
                    editor.resting = false
                }
            }
            _ => {}
        }
        Task::none()
    }
    /// A picture has left the list. If it was the wallpaper, its neighbour takes its place.
    fn part_with(&mut self, path: &str) -> Task<Message> {
        if self.pending.as_deref() == Some(path) {
            self.pending = None;
        }
        let heir = self.editor.as_mut().and_then(|editor| {
            let place = editor.shots.iter().position(|s| s.path == path)?;
            editor.shots.remove(place);
            let next = editor.shots.get(place).or(editor.shots.last())?;
            Some(next.path.clone())
        });
        if self.now != path {
            return self.save();
        }
        // Saved first: the editor may close before the next picture has opened.
        self.now = heir.unwrap_or_else(|| SOLIDS[0].0.into());
        let save = self.save();
        Task::batch([save, self.choose(self.now.clone())])
    }
    fn fate(&self, path: &str) -> Option<Fate> {
        let gnome = self.editor.as_ref().and_then(|e| e.gnome.as_deref());
        fate(path, &mine(), gnome)
    }
    // ---- views ---------------------------------------------------------------------
    pub fn background(&self, pixels: (u32, u32)) -> Element<'_, Message> {
        // A picture made for another size fills the monitor until its own is ready.
        let made = self
            .images
            .iter()
            .find(|m| m.pixels == pixels)
            .or(self.images.last());
        let area: Element<_> = match made {
            Some(made) => picture(made.image.clone())
                .width(Fill)
                .height(Fill)
                .content_fit(iced::ContentFit::Cover)
                .into(),
            None => space().into(),
        };
        let ground = solid(&self.now).unwrap_or(self.theme.palette().background);
        // Without niri's rule for the backdrop the clicks arrive here, otherwise in ground.rs.
        mouse_area(
            container(area)
                .center(Fill)
                .style(move |_| container::Style::default().background(ground)),
        )
        .on_press(Message::Ground(false))
        .on_right_press(Message::Ground(true))
        .into()
    }
    pub fn editor(&self) -> Element<'_, Message> {
        let plain = solid(&self.now).is_some();
        let mode = |glyph, name, light: bool| {
            (
                ui::icon(glyph, 16.).width(22).into(),
                name,
                self.light == light,
                Message::Style(Msg::Light(light)),
            )
        };
        let head = row![
            ui::title("꾸미기"),
            space::horizontal(),
            ui::segments([mode(g::SUN, "밝게", true), mode(g::MOON, "어둡게", false)]),
            ui::close(Message::Close)
        ]
        .spacing(12)
        .align_y(Center);

        let themes = THEMES.iter().enumerate().map(|(i, (_, name, _, _))| {
            let [bg, _, accent] = palette(i, self.light).map(color);
            // Ground and accent, half each.
            let halves = gradient::Linear::new(Radians(std::f32::consts::FRAC_PI_4 * 3.))
                .add_stop(0.499, bg)
                .add_stop(0.501, accent);
            dot(
                Gradient::Linear(halves).into(),
                self.index == i,
                name,
                Msg::Palette(i),
            )
        });
        let mut middle = row(themes).spacing(6).align_y(Center);
        if let Some(words) = &self.error {
            middle = middle.push(space().width(10)).push(
                text(shorten(words, 44))
                    .size(13)
                    .style(ui::warn)
                    .wrapping(text::Wrapping::None)
                    .align_x(iced::alignment::Horizontal::Right)
                    .width(Fill),
            );
        }

        let current = self.now.to_lowercase();
        let mut solids = row(SOLIDS.iter().filter_map(|(hex, name)| {
            let paint = solid(hex)?;
            let message = Msg::Choose((*hex).into());
            Some(dot(paint.into(), current == *hex, name, message))
        }))
        .spacing(6)
        .align_y(Center);
        let custom = SOLIDS.iter().all(|s| s.0 != current);
        if let Some(paint) = solid(&self.now).filter(|_| custom) {
            let message = Msg::Choose(self.now.clone());
            solids = solids.push(dot(paint.into(), true, &self.now, message))
        }
        let solids = solids.push(ui::icon_button(
            "\u{f020b}",
            "다른 색",
            Some(Message::Style(Msg::Ask)),
        ));
        let solids = solids.push((!self.hidden.is_empty()).then(|| {
            let show = ui::icon_button(
                g::EYE,
                "숨긴 사진 다시 보기",
                Some(Message::Style(Msg::Unhide)),
            );
            row![space::horizontal(), show]
        }));
        column![
            head,
            ui::gap(14),
            row![self.preview(), self.controls(plain)].spacing(24),
            ui::gap(14),
            middle,
            ui::gap(12),
            self.gallery(),
            ui::gap(12),
            solids,
        ]
        .into()
    }
    fn preview(&self) -> Element<'_, Message> {
        let size = self.view_size();
        let editor = self.editor.as_ref();
        let ground = solid(&self.now);
        let shown: Element<_> = match editor
            .and_then(|e| e.view.clone())
            .filter(|_| ground.is_none())
        {
            Some(view) => picture(view).width(Fill).height(Fill).into(),
            None => space().into(),
        };
        let back = container(shown)
            .width(size.width)
            .height(size.height)
            .style(move |theme: &Theme| container::Style {
                background: Some(ground.unwrap_or(Tone::of(theme).well).into()),
                border: border::rounded(ui::ITEM),
                ..Default::default()
            });
        let source = editor
            .and_then(|e| e.source.as_deref())
            .map(size_of)
            .filter(|_| !self.look().fit && ground.is_none());
        let stage = canvas(Stage {
            look: self.look(),
            source,
            screen: self.screen,
        })
        .width(size.width)
        .height(size.height);
        stack![back, stage].into()
    }
    fn controls(&self, plain: bool) -> Element<'_, Message> {
        let mut look = self.look();
        let changed = look != PLAIN && !plain;
        let mut list = column![];
        for (knob, glyph, name, (low, high)) in KNOBS {
            let off = plain || (knob == Knob::Zoom && look.fit);
            let value = *look.knob(knob);
            let bar = slider(low..=high, value, move |v| {
                if off {
                    Message::Idle
                } else {
                    Message::Style(Msg::Set(knob, v))
                }
            })
            .step(0.01_f32)
            .style(move |theme, status| {
                let mut s = ui::rail(theme, if off { slider::Status::Active } else { status });
                if off {
                    let t = Tone::of(theme);
                    s.rail.backgrounds = (t.track.into(), t.track.into());
                    s.handle.background = t.faint.into();
                }
                s
            });
            let tone = if off { ui::faint } else { ui::dim };
            list = list.push(
                row![
                    ui::tip(
                        ui::icon(glyph, 18.).width(24).style(tone),
                        name,
                        tooltip::Position::Left
                    ),
                    bar,
                    text(format!("{:.0}%", value * 100.))
                        .size(13)
                        .style(tone)
                        .width(42)
                        .align_x(iced::alignment::Horizontal::Right)
                ]
                .spacing(10)
                .height(42)
                .align_y(Center),
            );
        }
        let way = |fit: bool, name| {
            let on = look.fit == fit && !plain;
            let tone = move |t: Tone| match (plain, on) {
                (true, _) => t.faint,
                (_, true) => t.strong,
                _ => t.dim,
            };
            (
                pictogram(fit, tone),
                name,
                on,
                Message::Style(Msg::Fit(fit)),
            )
        };
        let reset = ui::icon_button(
            g::UNDO,
            "원본으로 되돌리기",
            changed.then_some(Message::Style(Msg::Reset)),
        );
        column![
            list,
            space::vertical(),
            row![
                ui::segments([way(false, "꽉 채우기"), way(true, "전체 보이기")]),
                space::horizontal(),
                reset
            ]
            .align_y(Center)
        ]
        // A wide screen has a flat preview, and the row below the sliders needs its place.
        .height(self.view_size().height.max(BOX.1))
        .into()
    }
    fn gallery(&self) -> Element<'_, Message> {
        let (w, h) = (THUMB.0 + 6., THUMB.1 + 6.);
        let add = button(container(ui::icon(g::ADD, 26.).style(ui::dim)).center(Fill))
            .padding(0)
            .width(THUMB.0)
            .height(THUMB.1)
            .style(ui::soft)
            .on_press(Message::Style(Msg::Add));
        let add = ui::tip(add, "사진 추가", tooltip::Position::Bottom);
        let mut cells = vec![container(add).padding(3).into()];
        // The ring moves at once; if the picture does not open, it goes back.
        let chosen = self.pending.as_ref().unwrap_or(&self.now);
        for shot in self.editor.iter().flat_map(|e| &e.shots) {
            let on = shot.path == *chosen;
            let inside: Element<_> = match &shot.image {
                Some(image) => picture(image.clone()).width(THUMB.0).height(THUMB.1).into(),
                None => container(space())
                    .width(THUMB.0)
                    .height(THUMB.1)
                    .style(|theme: &Theme| container::Style {
                        background: Some(Tone::of(theme).well.into()),
                        border: border::rounded(7),
                        ..Default::default()
                    })
                    .into(),
            };
            let cell = button(inside)
                .padding(3)
                .width(w)
                .height(h)
                .style(move |theme, status| ring(theme, status, on, ui::ITEM))
                .on_press(Message::Style(Msg::Choose(shot.path.clone())));
            let name = Path::new(&shot.path)
                .file_stem()
                .map(|s| s.to_string_lossy().replace('_', " "))
                .unwrap_or_default();
            let mut cell = ui::tip(cell, name, tooltip::Position::Bottom);
            if let Some(fate) = self.fate(&shot.path) {
                let (glyph, name) = match fate {
                    Fate::Bin => (g::TRASH, "휴지통으로 옮기기"),
                    Fate::Hide => (g::EYE_OFF, "목록에서 숨기기"),
                };
                let away = button(ui::icon(glyph, 15.).width(16).height(16))
                    .padding(5)
                    .style(|theme, status| {
                        let mut s = ui::ghost(theme, status);
                        if status == button::Status::Active {
                            s.background = Some(Tone::of(theme).bg.scale_alpha(0.88).into())
                        }
                        s.border = border::rounded(6);
                        s
                    })
                    .on_press(Message::Style(Msg::Remove(shot.path.clone())));
                let away = container(ui::tip(away, name, tooltip::Position::Bottom))
                    .width(w)
                    .padding(7)
                    .align_x(iced::Right);
                // Always there on the chosen one, on the others under the pointer.
                let away: Element<_> = if on {
                    away.into()
                } else {
                    hover(space().width(w).height(h), away)
                };
                cell = stack![cell, away].into();
            }
            cells.push(cell);
        }
        let mut rows = column![].spacing(8);
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            rows = rows.push(row(cells.by_ref().take(COLUMNS)).spacing(10));
        }
        ui::scrolling(rows)
            .id(GALLERY)
            .width(Fill)
            .height(Fill)
            .into()
    }
}
const GALLERY: &str = "wallpaper-gallery";
const COLUMNS: usize = 5;

// ---- parts of the editor ------------------------------------------------------------
/// Room for the preview in the editor.
const BOX: (f32, f32) = (400., 226.);
fn preview_size((w, h): (u32, u32)) -> Size {
    let ratio = w.max(1) as f32 / h.max(1) as f32;
    let width = BOX.0.min(BOX.1 * ratio);
    Size::new(width.round(), (width / ratio).round().max(40.))
}
fn reduce(photo: &RgbImage, most: u32) -> RgbImage {
    let (w, h) = photo.dimensions();
    let part = f64::from(most) / f64::from(w.max(h));
    if part >= 1. {
        return photo.clone();
    }
    let small = |v: u32| ((f64::from(v) * part).round() as u32).max(1);
    imageops::thumbnail(photo, small(w), small(h))
}
/// Keep the end: that is where a file name differs.
fn shorten(words: &str, most: usize) -> String {
    let n = words.chars().count();
    if n <= most {
        return words.into();
    }
    let (head, tail) = (most * 3 / 5, most * 2 / 5);
    let start: String = words.chars().take(head).collect();
    let end: String = words.chars().skip(n - tail).collect();
    format!("{start}…{end}")
}
fn ring(theme: &Theme, status: button::Status, on: bool, radius: f32) -> button::Style {
    let t = Tone::of(theme);
    let paint = match status {
        _ if on => t.accent,
        button::Status::Hovered | button::Status::Pressed => t.chosen,
        _ => Color::TRANSPARENT,
    };
    button::Style {
        background: None,
        border: border::rounded(radius + 1.).width(2).color(paint),
        ..Default::default()
    }
}
fn dot<'a>(paint: iced::Background, on: bool, name: &'a str, message: Msg) -> Element<'a, Message> {
    let inside =
        container(space().width(22).height(22)).style(move |theme: &Theme| container::Style {
            background: Some(paint),
            border: border::rounded(11).width(1).color(Tone::of(theme).faint),
            ..Default::default()
        });
    let whole = button(inside)
        .padding(4)
        .style(move |theme, status| ring(theme, status, on, 14.))
        .on_press(Message::Style(message));
    ui::tip(whole, name, tooltip::Position::Bottom)
}
/// A screen filled by the photo, or a whole photo inside the screen.
fn pictogram<'a>(whole: bool, tone: impl Fn(Tone) -> Color + Copy + 'a) -> Element<'a, Message> {
    let tone = move |theme: &Theme| tone(Tone::of(theme));
    let (w, h) = if whole { (7, 9) } else { (16, 9) };
    let photo =
        container(space().width(w).height(h)).style(move |theme: &Theme| container::Style {
            background: Some(tone(theme).into()),
            border: border::rounded(1),
            ..Default::default()
        });
    container(
        container(photo)
            .center_x(22)
            .center_y(15)
            .style(move |theme: &Theme| container::Style {
                border: border::rounded(3).width(1.5).color(tone(theme)),
                ..Default::default()
            }),
    )
    .center_y(20)
    .into()
}
/// Lies over the preview: the bar and dock at scale, and the hand that moves the photo.
struct Stage {
    look: Look,
    /// Size of the photo while it can be moved.
    source: Option<Size>,
    screen: Screen,
}
impl canvas::Program<Message> for Stage {
    /// Where the drag began, and how the photo lay then.
    type State = Option<(Point, Look)>;
    fn update(
        &self,
        drag: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let Event::Mouse(event) = event else {
            return None;
        };
        let photo = self.source?;
        let send = |msg| Some(canvas::Action::publish(Message::Style(msg)).and_capture());
        match event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                *drag = Some((cursor.position_over(bounds)?, self.look));
                Some(canvas::Action::capture())
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                drag.take().map(|_| canvas::Action::request_redraw())
            }
            mouse::Event::CursorMoved { .. } => {
                let (start, look) = (*drag)?;
                let moved = look.dragged(photo, bounds.size(), cursor.position()? - start);
                send(Msg::Drag(moved.x, moved.y))
            }
            mouse::Event::WheelScrolled { delta } => {
                let at = cursor.position_in(bounds)?;
                let steps = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => y / 20.,
                };
                let (x, y) = (at.x / bounds.width, at.y / bounds.height);
                send(Msg::Zoom(steps.clamp(-4., 4.), x, y))
            }
            _ => None,
        }
    }
    fn draw(
        &self,
        _drag: &Self::State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let t = Tone::of(theme);
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let line = canvas::Stroke::default().with_color(t.line).with_width(1.);
        let edge = canvas::Path::rounded_rectangle(
            Point::new(0.5, 0.5),
            bounds.size() - Size::new(1., 1.),
            ui::ITEM.into(),
        );
        frame.stroke(&edge, line);
        let part = bounds.width / self.screen.size.0.max(1) as f32;
        for [x, y, w, h] in self.screen.bars.map(|b| b.map(|v| v * part)) {
            if w < 1. || h < 1. {
                continue;
            }
            let bar =
                canvas::Path::rounded_rectangle(Point::new(x, y), Size::new(w, h), (h / 3.).into());
            frame.fill(&bar, t.bg.scale_alpha(0.96));
            frame.stroke(&bar, line);
        }
        vec![frame.into_geometry()]
    }
    fn mouse_interaction(
        &self,
        drag: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match (self.source, drag) {
            (Some(_), Some(_)) => mouse::Interaction::Grabbing,
            (Some(_), None) if cursor.is_over(bounds) => mouse::Interaction::Grab,
            _ => mouse::Interaction::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn photo(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 90])
        })
    }
    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }
    #[test]
    fn theme_files_match_the_installed_ones() {
        let ink = THEMES[theme_named(DEFAULT).unwrap()].2;
        let [borders, mako, lock] = theme_files(ink, false);
        assert_eq!(borders, include_str!("../config/niri/theme/colors.kdl"));
        assert_eq!(mako, include_str!("../config/niri/theme/mako"));
        assert_eq!(lock, include_str!("../config/swaylock/config"));
    }
    #[test]
    fn urgent_notifications_and_the_lock_screen_follow_the_mode() {
        let plum = theme_named("plum").unwrap();
        let [_, mako, lock] = theme_files(palette(plum, true), true);
        assert!(mako.ends_with("[urgency=critical]\nborder-color=#a8520a\n"));
        assert!(lock.contains("\ncolor=f6edf4\n") && lock.contains("\nring-wrong-color=b3261e\n"));
    }
    #[test]
    fn a_lock_screen_written_by_hand_is_kept() {
        assert!(generated("# niri-desktop\ncolor=000000\n"));
        assert!(generated(
            "# niri_theme.py가 쓴다. 테마를 바꾸면 덮어쓴다\n"
        ));
        assert!(!generated("# my colours, not niri-desktop\ncolor=000000\n"));
        assert!(!generated("color=000000\n") && !generated(""));
    }
    #[test]
    fn old_apps_keep_their_accent() {
        assert_eq!(gtk_theme("Yaru-blue", false).unwrap(), "Yaru-blue-dark");
        assert_eq!(gtk_theme("Yaru-blue-dark", true).unwrap(), "Yaru-blue");
        assert_eq!(gtk_theme("Adwaita", true).unwrap(), "Adwaita");
        assert_eq!(gtk_theme("Orchis", false), None);
    }
    #[test]
    fn theme_command() {
        let pine = theme_named("pine");
        assert_eq!(theme_words("pine light"), Some((pine, Some(true))));
        assert_eq!(theme_words("dark"), Some((None, Some(false))));
        assert_eq!(theme_words("paper"), Some((pine, None)));
        assert_eq!(theme_words("pine bright"), None);
        assert_eq!(theme_words(""), None);
    }
    #[test]
    fn saved_looks_stay_within_reach() {
        let saved = json!({"zoom": 9, "x": -1, "light": 0.65, "blur": "no", "fit": 1});
        let look = Look::read(&saved);
        assert_eq!(
            (look.zoom, look.x, look.blur, look.fit),
            (4., 0., 0., false)
        );
        assert_eq!(look.write()["light"], 0.65);
        assert_eq!(Look::read(&look.write()), look);
        assert_eq!(Look::read(&Value::Null), PLAIN);
    }
    #[test]
    fn a_dragged_photo_follows_the_hand() {
        let (wide, view) = (Size::new(4000., 1000.), Size::new(400., 200.));
        assert_eq!(PLAIN.cover(wide, view), [1000., 0., 2000., 1000.]);
        // 400 pixels are hidden, so 100 of them are a quarter of the way.
        let look = PLAIN.dragged(wide, view, iced::Vector::new(100., 50.));
        assert_eq!((look.x, look.y), (0.25, 0.5));
        let far = PLAIN.dragged(wide, view, iced::Vector::new(-900., 0.));
        assert_eq!(far.x, 1.);
    }
    #[test]
    fn the_wheel_enlarges_what_is_under_the_pointer() {
        let (size, view) = (Size::new(1600., 900.), Size::new(400., 225.));
        let at = Point::new(0.25, 0.75);
        let under = |look: &Look| {
            let [x, y, w, h] = look.cover(size, view);
            (x + w * at.x, y + h * at.y)
        };
        let near_by = PLAIN.zoomed(size, view, 6., at);
        assert!(near_by.zoom > 1.5);
        let (a, b) = (under(&PLAIN), under(&near_by));
        assert!(near(a.0, b.0) && near(a.1, b.1), "{a:?} {b:?}");
        assert_eq!(PLAIN.zoomed(size, view, 99., at).zoom, 4.);
        assert_eq!(near_by.zoomed(size, view, -99., at).zoom, 1.);
    }
    #[test]
    fn wallpapers_have_exactly_the_asked_size() {
        let source = photo(300, 500);
        for look in [
            PLAIN,
            Look { fit: true, ..PLAIN },
            Look {
                zoom: 3.3,
                x: 1.,
                y: 0.,
                blur: 0.5,
                ..PLAIN
            },
        ] {
            let out = compose(&source, &look, 160, 90, FilterType::Triangle);
            assert_eq!(out.dimensions(), (160, 90));
        }
    }
    #[test]
    fn a_whole_picture_ignores_zoom_and_has_a_dark_backdrop() {
        let white = RgbImage::from_pixel(100, 100, Rgb([255; 3]));
        let look = Look {
            fit: true,
            zoom: 4.,
            ..PLAIN
        };
        let out = compose(&white, &look, 200, 100, FilterType::Triangle);
        assert_eq!(out.get_pixel(100, 50).0, [255; 3]);
        assert_eq!(out.get_pixel(55, 2).0, [255; 3]);
        let side = out.get_pixel(5, 50).0[0];
        assert!((135..146).contains(&side), "{side}");
    }
    #[test]
    fn tone_matches_the_old_editor() {
        let mut one = RgbImage::from_pixel(1, 1, Rgb([200, 100, 50]));
        toned(&mut one, 0., 0.5);
        let [r, g, b] = one.get_pixel(0, 0).0;
        assert!(r == g && g == b && (61..=63).contains(&r), "{r}");
        assert_eq!(enough((1920, 1080), &PLAIN), (1920, 1080));
        assert_eq!(
            enough((1920, 1080), &Look { blur: 1., ..PLAIN }),
            (480, 270)
        );
    }
    #[test]
    fn opens_turned_and_misnamed_pictures() {
        use image::ImageEncoder;
        let folder = tempfile::tempdir().unwrap();
        // Orientation 6: the camera was held upright.
        let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        let turned = folder.path().join("turned.jpg");
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(File::create(&turned).unwrap());
        encoder.set_exif_metadata(exif).unwrap();
        encoder.encode_image(&photo(40, 20)).unwrap();
        let photo_of = |p: &Path| load(p.to_str().unwrap(), 640);
        assert_eq!(photo_of(&turned).unwrap().dimensions(), (20, 40));
        let png = folder.path().join("really-a.png.jpg");
        photo(30, 10)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(photo_of(&png).unwrap().dimensions(), (30, 10));
        let text = folder.path().join("letter.jpg");
        fs::write(&text, "dear").unwrap();
        assert!(photo_of(&text).is_none());
    }
    #[test]
    fn see_through_parts_are_dark() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("clear.png");
        RgbaImage::new(4, 4).save(&path).unwrap();
        let out = load(path.to_str().unwrap(), 640).unwrap();
        assert_eq!(out.get_pixel(1, 1).0, [0x1e, 0x1e, 0x2e]);
    }
    #[test]
    fn recognises_phone_formats_by_content() {
        assert!(is_picture(b"\0\0\0\x24ftypheic\0\0\0\0mif1heic"));
        assert!(is_picture(b"\0\0\0\x20ftypavif\0\0\0\0avifmif1"));
        assert!(is_picture(b"\xff\x0a\xfa\x0b") && is_picture(b"GIF89a"));
        assert!(!is_picture(b"\0\0\0\x20ftypisom\0\0\0\0"));
        assert!(!is_picture(b"#!/bin/sh") && !is_picture(b""));
        assert!(is_drawing(
            b"<?xml version=\"1.0\"?>\n<!-- a -->\n<svg viewBox=\"0 0 1 1\">"
        ));
        // GNOME's list of changing pictures is not a picture, and neither is text about one.
        assert!(!is_drawing(
            b"<?xml version=\"1.0\"?>\n<background><static>"
        ));
        assert!(!is_drawing(b"see <svg>") && !is_drawing(b""));
    }
    #[test]
    fn lists_own_pictures_first_and_newest_first() {
        let folder = tempfile::tempdir().unwrap();
        let (own, shared) = (folder.path().join("own"), folder.path().join("shared"));
        let touch = |path: PathBuf, age: u64| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let f = File::create(path).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        };
        touch(own.join("old.JPG"), 900);
        touch(own.join("new.heic"), 10);
        touch(own.join("notes.txt"), 1);
        touch(own.join("folder.png/inside.png"), 1);
        touch(shared.join("b.png"), 1);
        touch(shared.join("A.webp"), 50);
        let names: Vec<_> = listed(&own, &shared)
            .iter()
            .map(|p| name_of(p).to_owned())
            .collect();
        assert_eq!(names, ["new.heic", "old.JPG", "A.webp", "b.png"]);
        assert!(listed(&folder.path().join("none"), &folder.path().join("none")).is_empty());
    }
    #[test]
    fn added_pictures_are_copied_under_a_free_name() {
        let folder = tempfile::tempdir().unwrap();
        let (from, own) = (folder.path().join("from"), folder.path().join("own"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&own).unwrap();
        let write = |folder: &Path, name: &str, content: &str| {
            fs::write(folder.join(name), content).unwrap();
            folder.join(name).to_str().unwrap().to_owned()
        };
        let file = |folder: &Path, name: &str| write(folder, name, name);
        // Another picture of the same length.
        write(&own, "trip.JPG", "GPJ.pirt");
        file(&own, "trip 2.JPG");
        let paths = [
            file(&from, "trip.JPG"),
            file(&from, "bad.png"),
            file(&from, "scan.of.2026"),
        ];
        let opens = |p: &str| !p.ends_with("bad.png");
        let taken = take(&paths, &own, Path::new(SYSTEM), opens);
        assert_eq!(fs::read(own.join("trip 3.JPG")).unwrap(), b"trip.JPG");
        assert_eq!(
            taken.all.last().map(String::as_str),
            own.join("scan.of.2026.jpg").to_str()
        );
        assert_eq!(
            taken.error.unwrap(),
            "이 파일은 사진으로 열 수 없습니다: bad.png"
        );
        // One that is there already is used where it is.
        let kept = file(&own, "here.png");
        let taken = take(std::slice::from_ref(&kept), &own, Path::new(SYSTEM), opens);
        assert_eq!(taken.all, [kept]);
        assert_eq!(fs::read_dir(&own).unwrap().count(), 5);
        // The same picture again does not fill the folder, under whatever name it comes.
        let again = write(&from, "background", "trip.JPG");
        let taken = take(&[again], &own, Path::new(SYSTEM), opens);
        assert_eq!(
            taken.all.last().map(String::as_str),
            own.join("trip 3.JPG").to_str()
        );
        assert!(taken.error.is_none());
        assert_eq!(fs::read_dir(&own).unwrap().count(), 5);
    }
    #[test]
    fn pictures_chosen_in_other_programs_are_noticed() {
        let at = |name: &str, s| {
            let when = SystemTime::UNIX_EPOCH + Duration::from_secs(s);
            Some((name.to_owned(), Some(when)))
        };
        let old = [at("/a", 1), at("/b", 1)];
        assert_eq!(newly_shown(&old, &old, false), None);
        // The portal writes both, always under the same name.
        let both = [at("/c", 2), at("/c", 2)];
        assert_eq!(newly_shown(&old, &both, true).unwrap(), "/c");
        let later = [at("/c", 3), at("/c", 3)];
        assert_eq!(newly_shown(&both, &later, false).unwrap(), "/c");
        // Only one of them, or one that cannot be shown.
        let light = [at("/a", 1), at("/c", 2)];
        assert_eq!(newly_shown(&old, &light, false).unwrap(), "/c");
        assert_eq!(newly_shown(&old, &[None, None], false), None);
    }
    #[test]
    fn only_own_pictures_go_to_the_bin() {
        let mine = Path::new("/home/a/backgrounds");
        let (own, system) = ("/home/a/backgrounds/x.jpg", "/usr/share/backgrounds/y.png");
        assert_eq!(fate(own, mine, None), Some(Fate::Bin));
        assert_eq!(fate(own, mine, Some(own)), Some(Fate::Hide));
        assert_eq!(fate(system, mine, None), Some(Fate::Hide));
        assert_eq!(fate("/home/a/other/z.jpg", mine, None), None);
        assert_eq!(fate("#1f3a5f", mine, None), None);
    }
    #[test]
    fn colours_from_settings_and_the_dialog() {
        assert!(solid("#1F3a5f").is_some());
        assert!(solid("#12345").is_none() && solid("#+12345").is_none());
        assert!(solid("/a.png").is_none());
        assert_eq!(chosen_colour("rgb(31,58,95)").unwrap(), "#1f3a5f");
        assert_eq!(chosen_colour("rgba(255, 0, 7, 0.5)").unwrap(), "#ff0007");
        assert_eq!(chosen_colour(""), None);
    }
    #[test]
    fn file_addresses_survive_korean_names() {
        let path = "/home/a b/사진 100%.jpg";
        let uri = file_uri(path);
        assert!(uri.is_ascii() && !uri.contains(' '));
        assert_eq!(unescape(uri.strip_prefix("file://").unwrap()), path);
        assert_eq!(unescape("/50%"), "/50%");
    }
    #[test]
    fn finished_wallpapers_are_read_back_and_limited() {
        let folder = tempfile::tempdir().unwrap();
        for i in 0..6 {
            let file = folder.path().join(format!("{i}.raw"));
            let made = Made {
                pixels: (4, 2),
                image: handle(photo(4, 2)),
                file: file.clone(),
                kept: false,
            };
            write_screen(&made).unwrap();
            let at = SystemTime::now() - Duration::from_secs(60 - i * 10);
            File::open(&file).unwrap().set_modified(at).unwrap();
        }
        let last = folder.path().join("5.raw");
        let Some(Handle::Rgba { width, height, .. }) = read_screen(&last) else {
            panic!("not read")
        };
        assert_eq!((width, height), (4, 2));
        tidy(folder.path());
        assert!(!folder.path().join("1.raw").exists() && folder.path().join("2.raw").exists());
        fs::write(&last, b"half").unwrap();
        assert!(read_screen(&last).is_none());
    }
    #[test]
    fn every_monitor_size_gets_its_own_picture() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("wide.png");
        photo(200, 100).save(&path).unwrap();
        let sizes = [(40, 20), (30, 60)];
        let made = paint(path.to_str().unwrap(), &PLAIN, &sizes, None).unwrap();
        for (made, size) in made.iter().zip(sizes) {
            let Handle::Rgba { width, height, .. } = made.image else {
                panic!("not pixels")
            };
            assert_eq!((made.pixels, (width, height)), (size, size));
        }
        assert_ne!(made[0].file, made[1].file);
        assert!(paint("/nowhere.png", &PLAIN, &sizes, None).is_none());
    }
    #[test]
    fn a_change_during_a_save_is_saved_next() {
        // The tasks are never run, so nothing is written.
        let mut style = Style::new();
        let _ = style.update(Msg::Choose("#102030".into()));
        assert!(style.saving && !style.save_again);
        let _ = style.update(Msg::Choose("#405060".into()));
        assert!(style.save_again);
        let _ = style.update(Msg::Saved(None, None));
        assert!(style.saving && !style.save_again);
        let _ = style.update(Msg::Saved(Some("꽉 찼습니다".into()), None));
        assert!(!style.saving && style.error.is_some());
        assert_eq!(style.now, "#405060");
    }
    #[test]
    fn the_preview_has_the_shape_of_the_monitor() {
        assert_eq!(preview_size((1920, 1080)), Size::new(400., 225.));
        let tall = preview_size((1080, 1920));
        assert!(tall.height <= BOX.1 && near(tall.width / tall.height, 0.5625));
    }
    #[test]
    fn long_messages_keep_the_end_of_the_name() {
        assert_eq!(shorten("짧은 말", 10), "짧은 말");
        let short = shorten(&format!("{}.heic", "가".repeat(60)), 20);
        assert_eq!(short.chars().count(), 21);
        assert!(short.ends_with(".heic"));
    }
}
