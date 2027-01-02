//! StatusNotifier host and D-Bus menus. Stay a host while another desktop owns
//! the watcher, taking over only after it releases the bus name.
use crate::{
    calendar::{fit, plain},
    dock,
    ui::{self, g},
};
use iced::{
    Alignment::Center,
    Element,
    Length::Fill,
    Subscription, Task, border,
    futures::{FutureExt, SinkExt, Stream, StreamExt, channel::mpsc, future::join_all},
    mouse::ScrollDelta,
    task::Handle,
    widget::{
        Column, MouseArea, Row, button, column, container, image, mouse_area, row, space, stack,
        svg, text,
    },
};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use zbus::{
    Connection, MessageStream, Proxy, fdo,
    message::Header,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
type Props = HashMap<String, OwnedValue>;
/// Width, height and pixels of each size.
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type Node = (i32, Props, Vec<OwnedValue>);
type Registry = Arc<Mutex<BTreeMap<String, String>>>;

fn endpoint(name: &str) -> (&str, &str) {
    name.find('/')
        .map_or((name, "/StatusNotifierItem"), |pos| name.split_at(pos))
}

struct Watcher(Registry);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] bus: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| fdo::Error::Failed("Missing sender".into()))?
            .as_str();
        let id = if service.starts_with('/') {
            ObjectPath::try_from(service)
                .map_err(|_| fdo::Error::InvalidArgs("Invalid object path".into()))?;
            format!("{sender}{service}")
        } else {
            let (name, path) = endpoint(service);
            let name = zbus::names::BusName::try_from(name)
                .map_err(|_| fdo::Error::InvalidArgs("Invalid service".into()))?;
            ObjectPath::try_from(path)
                .map_err(|_| fdo::Error::InvalidArgs("Invalid object path".into()))?;
            let owner = fdo::DBusProxy::new(bus)
                .await?
                .get_name_owner(name.clone())
                .await?;
            if owner.as_str() != sender {
                return Err(fdo::Error::AccessDenied("Unrelated service".into()));
            }
            format!("{name}{path}")
        };
        let fresh = self
            .0
            .lock()
            .unwrap()
            .insert(id.clone(), sender.to_owned())
            .is_none();
        if fresh {
            Self::status_notifier_item_registered(&emitter, &id).await?;
            self.registered_status_notifier_items_changed(&emitter)
                .await?;
        }
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        _host: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        Self::status_notifier_host_registered(&emitter).await?;
        Ok(())
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[derive(Debug, Clone)]
enum Icon {
    Named(PathBuf),
    Bitmap(image::Handle),
    Initial(String),
}
impl PartialEq for Icon {
    /// By content: every new image handle has an id of its own.
    fn eq(&self, other: &Self) -> bool {
        use image::Handle as H;
        match (self, other) {
            (Icon::Named(a), Icon::Named(b)) => a == b,
            (Icon::Initial(a), Icon::Initial(b)) => a == b,
            (Icon::Bitmap(H::Bytes(_, a)), Icon::Bitmap(H::Bytes(_, b))) => a == b,
            (
                Icon::Bitmap(H::Rgba {
                    width: w,
                    pixels: a,
                    ..
                }),
                Icon::Bitmap(H::Rgba {
                    width: v,
                    pixels: b,
                    ..
                }),
            ) => w == v && a == b,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    bus: Connection,
    service: String,
    path: String,
    menu_path: Option<String>,
    title: String,
    /// What the app says about its state right now.
    words: String,
    kind: String,
    icon: Icon,
    only_menu: bool,
    /// Wants to be noticed but has no icon for that.
    alert: bool,
}
impl Item {
    fn is(&self, other: &Item) -> bool {
        self.service == other.service && self.path == other.path
    }
}
impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.is(other)
            && self.menu_path == other.menu_path
            && self.title == other.title
            && self.words == other.words
            && self.icon == other.icon
            && self.only_menu == other.only_menu
            && self.alert == other.alert
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mark {
    Check(bool),
    Radio(bool),
}
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    id: i32,
    label: String,
    enabled: bool,
    separator: bool,
    sub: bool,
    mark: Option<Mark>,
    icon: Option<Icon>,
    keys: String,
}
/// The submenus that lead to the shown level, with their names.
type Trail = Vec<(i32, String)>;

#[derive(Debug, Clone)]
pub enum Msg {
    /// Words for the bar to show under the pointer.
    Hint(String, Option<String>),
    ShowMenu,
    Close,
    Items(Vec<Item>),
    /// All icons in one panel, for narrow screens.
    Fold,
    /// Back from a menu to that list.
    List,
    Open(Item),
    Context(Item, Trail),
    Second(Item),
    Wheel(Item, ScrollDelta),
    Layout(u64, Item, Trail, Vec<Entry>),
    Press(Item, i32),
    Ignore,
}
impl Msg {
    /// Sent by a click on an icon, as opposed to the answer of an app.
    pub fn clicked(&self) -> bool {
        match self {
            Msg::Fold | Msg::Open(_) | Msg::Second(_) | Msg::Wheel(..) => true,
            Msg::Context(_, trail) => trail.is_empty(),
            _ => false,
        }
    }
}

/// Whole steps of a wheel, down and right being positive. A wheel click arrives twice, as a
/// line and as pixels; a touchpad sends only pixels.
#[derive(Default)]
pub struct Wheel {
    rest: (f32, f32),
    clicked: Option<Instant>,
}
impl Wheel {
    pub fn turn(&mut self, delta: ScrollDelta, now: Instant) -> (i32, i32) {
        const STEP: f32 = 40.;
        match delta {
            ScrollDelta::Lines { x, y } => {
                self.rest = (0., 0.);
                self.clicked = Some(now);
                let step = |v: f32| if v == 0. { 0 } else { -v.signum() as i32 };
                (step(x), step(y))
            }
            ScrollDelta::Pixels { .. }
                if self
                    .clicked
                    .is_some_and(|at| now.duration_since(at) < Duration::from_millis(150)) =>
            {
                (0, 0)
            }
            ScrollDelta::Pixels { x, y } => {
                let take = |rest: &mut f32, v: f32| {
                    *rest -= v;
                    let steps = (*rest / STEP).trunc();
                    *rest -= steps * STEP;
                    steps as i32
                };
                (take(&mut self.rest.0, x), take(&mut self.rest.1, y))
            }
        }
    }
}

// ---- icons ---------------------------------------------------------------------
const TYPES: [&str; 3] = ["svg", "png", "webp"];
fn is_picture(file: &Path) -> bool {
    file.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| TYPES.contains(&e.to_ascii_lowercase().as_str()))
}
/// Status icons are not application icons, so the dock's index does not hold them.
fn status_icon(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let bases = dirs::data_dir()
        .into_iter()
        .chain([PathBuf::from("/usr/local/share"), "/usr/share".into()]);
    for base in bases {
        for theme in ["Yaru", "hicolor", "Adwaita"] {
            for size in [
                "scalable", "symbolic", "24x24", "22x22", "32x32", "48x48", "16x16",
            ] {
                for group in ["status", "panel", "apps", "legacy", "devices", "actions"] {
                    let stem = base.join("icons").join(theme).join(size).join(group);
                    for kind in &TYPES[..2] {
                        let file = stem.join(format!("{name}.{kind}"));
                        if file.is_file() {
                            return Some(file);
                        }
                    }
                }
            }
        }
    }
    None
}
/// An icon name or file from an app, looked up everywhere the system keeps icons.
pub fn named(name: &str) -> Option<PathBuf> {
    static STATUS: LazyLock<Mutex<HashMap<String, Option<PathBuf>>>> =
        LazyLock::new(Default::default);
    if name.starts_with('/') {
        return dock::icon_for(name).filter(|file| is_picture(file));
    }
    dock::icon_for(name).or_else(|| {
        STATUS
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_insert_with(|| {
                status_icon(name).or_else(|| status_icon(&format!("{name}-symbolic")))
            })
            .clone()
    })
}
/// Apps may ship a folder with their own icons, flat or laid out like an icon theme.
fn bundled(folder: &str, name: &str) -> Option<PathBuf> {
    let root = Path::new(folder);
    if name.is_empty() || name.contains('/') || !root.is_absolute() {
        return None;
    }
    // The system's folders are known already, and far too big to walk through.
    if Path::new("/usr/share/icons").starts_with(root) || root.ends_with(".local/share/icons") {
        return None;
    }
    let fits = |file: &Path| {
        is_picture(file)
            && (file.file_stem().and_then(|s| s.to_str()) == Some(name)
                || file.file_name().and_then(|s| s.to_str()) == Some(name))
    };
    let (mut folders, mut best, mut budget) = (vec![root.to_owned()], None, 4000);
    while let Some(folder) = folders.pop() {
        let Ok(files) = std::fs::read_dir(&folder) else {
            continue;
        };
        for file in files.flatten().map(|f| f.path()) {
            budget -= 1;
            if budget == 0 {
                return best.map(|(_, file)| file);
            }
            if file.is_dir() && !file.is_symlink() {
                folders.push(file);
            } else if fits(&file) {
                // Vectors first, then the size closest to a sharp 18 px icon.
                let size = folder
                    .components()
                    .filter_map(|part| part.as_os_str().to_str()?.split_once('x')?.0.parse().ok())
                    .next_back()
                    .unwrap_or(32_i32);
                let far = if file.extension().is_some_and(|e| e == "svg") {
                    -1
                } else {
                    (size - 36).abs()
                };
                if best.as_ref().is_none_or(|(b, _)| far < *b) {
                    best = Some((far, file));
                }
            }
        }
    }
    best.map(|(_, file)| file)
}
/// A picture file; symbolic ones take the colour of the text.
pub fn picture<'a, M: 'a>(file: &Path, size: f32) -> Element<'a, M> {
    if file.extension().is_none_or(|e| e != "svg") {
        return image(file.to_owned()).width(size).height(size).into();
    }
    let symbolic = file
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.ends_with("-symbolic"));
    svg(file.to_owned())
        .width(size)
        .height(size)
        .style(move |theme: &iced::Theme, _| svg::Style {
            color: symbolic.then(|| ui::Tone::of(theme).strong),
        })
        .into()
}
impl Icon {
    fn view<'a, M: 'a>(&self, size: f32) -> Element<'a, M> {
        match self {
            Icon::Named(file) => picture(file, size),
            Icon::Bitmap(handle) => image(handle.clone()).width(size).height(size).into(),
            Icon::Initial(initial) => ui::app_icon(None, initial, size),
        }
    }
}

fn string<'a>(props: &'a Props, key: &str) -> &'a str {
    props
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
}

fn boolean(props: &Props, key: &str, fallback: bool) -> bool {
    props
        .get(key)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(fallback)
}

fn pixmap(raw: OwnedValue) -> Option<Icon> {
    // SNI uses network byte order ARGB. Ignore malformed or oversized images.
    let images: Pixmaps = raw.try_into().ok()?;
    let (w, h, mut pixels) = images
        .into_iter()
        .filter(|(w, h, pixels)| {
            (1..=512).contains(w) && (1..=512).contains(h) && pixels.len() == (4 * w * h) as usize
        })
        .min_by_key(|(w, h, _)| (w - 32).abs() + (h - 32).abs())?;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.rotate_left(1);
    }
    Some(Icon::Bitmap(image::Handle::from_rgba(
        w as u32, h as u32, pixels,
    )))
}

/// The app's live icon first; guesses from its name only when it offers none.
fn icon_of(props: &mut Props, attention: bool, title: &str, kind: &str) -> (Icon, bool) {
    let folder = string(props, "IconThemePath").to_owned();
    let mut find = |prefix: &str| {
        let name = string(props, &format!("{prefix}IconName"));
        bundled(&folder, name)
            .or_else(|| named(name))
            .map(Icon::Named)
            .or_else(|| {
                props
                    .remove(&format!("{prefix}IconPixmap"))
                    .and_then(pixmap)
            })
    };
    if attention && let Some(icon) = find("Attention") {
        return (icon, false);
    }
    let icon = find("")
        .or_else(|| {
            [&format!("{}-desktop", title.to_lowercase()), kind]
                .into_iter()
                .find_map(dock::icon_for)
                .map(Icon::Named)
        })
        .unwrap_or_else(|| Icon::Initial(title.chars().next().unwrap_or('•').into()));
    (icon, attention)
}
/// The status text of an app, in a few short lines.
fn words_of(props: &Props) -> Option<String> {
    let (_, _, title, body): (String, Pixmaps, String, String) =
        props.get("ToolTip")?.try_clone().ok()?.try_into().ok()?;
    const TAGS: [&str; 14] = [
        "b", "i", "u", "a", "img", "br", "p", "div", "span", "font", "qt", "table", "tr", "td",
    ];
    let mut lines: Vec<String> = vec![];
    for line in plain(&format!("{title}\n{body}"), &TAGS).lines() {
        let line = fit(line, 30., 1);
        if !line.is_empty() && !lines.contains(&line) && lines.len() < 5 {
            lines.push(line);
        }
    }
    Some(lines.join("\n")).filter(|s| !s.is_empty())
}

async fn get_item(bus: &Connection, entry: &str) -> Option<Item> {
    let (name, path) = endpoint(entry);
    let properties = Proxy::new(bus, name, path, "org.freedesktop.DBus.Properties")
        .await
        .ok()?;
    let mut props: Props = properties.call("GetAll", &(ITEM,)).await.ok()?;
    let status = string(&props, "Status");
    if status == "Passive" {
        return None;
    }
    let attention = status == "NeedsAttention";
    let kind = string(&props, "Id").to_lowercase();
    let title = if kind.ends_with("podbag") {
        "Podbag".to_owned()
    } else if kind.ends_with("firecrab") {
        "Firecrab".to_owned()
    } else {
        // The input method adds a paragraph to its name.
        string(&props, "Title")
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(45)
            .collect()
    };
    let title = if title.is_empty() {
        kind.chars().take(34).collect()
    } else {
        title
    };
    let (icon, alert) = icon_of(&mut props, attention, &title, &kind);
    let menu_path = props
        .get("Menu")
        .and_then(|v| <&ObjectPath<'_>>::try_from(v).ok())
        .map(|p| p.as_str().to_owned())
        .filter(|p| p != "/" && p != "/NO_DBUSMENU");
    Some(Item {
        bus: bus.clone(),
        service: name.into(),
        path: path.into(),
        menu_path,
        words: words_of(&props).unwrap_or_else(|| title.clone()),
        title,
        kind,
        icon,
        only_menu: boolean(&props, "ItemIsMenu", false),
        alert,
    })
}

async fn connect_watcher(bus: &Connection, host: &str) -> zbus::Result<bool> {
    // DoNotQueue never replaces an existing watcher.
    match bus
        .request_name_with_flags(WATCHER, fdo::RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(_) => Ok(true),
        Err(zbus::Error::NameTaken) => {
            let proxy = Proxy::new(bus, WATCHER, PATH, WATCHER).await?;
            let _ = timeout(
                Duration::from_millis(750),
                proxy.call_method("RegisterStatusNotifierHost", &(host,)),
            )
            .await;
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

/// Bus names count up (":1.42"), so the newest app comes last and the others stay in place.
fn seniority(owner: &str) -> u64 {
    owner
        .rsplit('.')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(u64::MAX)
}

async fn read_registry(bus: &Connection, registry: &Registry, local: bool) -> Vec<Item> {
    if !local {
        // Mirror the current roster so existing indicators survive a watcher handoff.
        let remote = async {
            let proxy = Proxy::new(bus, WATCHER, PATH, "org.freedesktop.DBus.Properties").await?;
            let list: OwnedValue = proxy
                .call("Get", &(WATCHER, "RegisteredStatusNotifierItems"))
                .await?;
            Vec::<String>::try_from(list).map_err(zbus::Error::from)
        };
        if let Ok(Ok(entries)) = timeout(Duration::from_millis(900), remote).await {
            let mut next = BTreeMap::new();
            if let Ok(dbus) = fdo::DBusProxy::new(bus).await {
                for entry in entries.into_iter().take(80) {
                    let (service, _) = endpoint(&entry);
                    if let Ok(name) = zbus::names::BusName::try_from(service)
                        && let Ok(owner) = dbus.get_name_owner(name).await
                    {
                        next.insert(entry, owner.to_string());
                    }
                }
                *registry.lock().unwrap() = next;
            }
        }
    }
    let mut entries: Vec<_> = registry.lock().unwrap().clone().into_iter().collect();
    entries.sort_by_key(|(_, owner)| seniority(owner));
    join_all(
        entries
            .iter()
            .take(80)
            .map(|(id, _)| timeout(Duration::from_millis(800), get_item(bus, id))),
    )
    .await
    .into_iter()
    .filter_map(|r| r.ok().flatten())
    .collect()
}

async fn watch(out: &mut mpsc::Sender<Msg>) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    let registry = Registry::default();
    bus.object_server()
        .at(PATH, Watcher(registry.clone()))
        .await?;
    let host = format!("org.kde.StatusNotifierHost-{}-1", std::process::id());
    bus.request_name(host.as_str()).await?;
    let dbus = fdo::DBusProxy::new(&bus).await?;
    let mut owners = dbus.receive_name_owner_changed().await?;
    let mut watchers = MessageStream::for_match_rule(
        "type='signal',interface='org.kde.StatusNotifierWatcher'",
        &bus,
        Some(96),
    )
    .await?;
    let mut icons = MessageStream::for_match_rule(
        "type='signal',interface='org.kde.StatusNotifierItem'",
        &bus,
        Some(96),
    )
    .await?;
    let mut local = connect_watcher(&bus, &host).await?;
    let emitter = SignalEmitter::new(&bus, PATH)?;
    let mut changed = true;
    let mut last = None;
    let mut next_refresh = tokio::time::Instant::now() + Duration::from_millis(65);
    loop {
        tokio::select! {
            event=owners.next()=> {
                let Some(event)=event else { break };
                let args=event.args()?;
                let name=args.name.as_str();
                if name==WATCHER {
                    if args.new_owner.as_ref().map(|n| n.as_str()) != bus.unique_name().map(|n| n.as_str()) {
                        local=connect_watcher(&bus,&host).await?;
                    }
                    changed=true;
                } else if args.old_owner.is_some() {
                    let lost:Vec<_>={
                        let mut map=registry.lock().unwrap();
                        let lost:Vec<_>=map.iter().filter(|(k,owner)| owner.as_str()==name || endpoint(k).0==name)
                            .map(|(k,_)| k.clone()).collect();
                        for key in &lost {map.remove(key);}
                        lost
                    };
                    if local && !lost.is_empty() {
                        for id in &lost { Watcher::status_notifier_item_unregistered(&emitter,id).await?; }
                        Watcher(registry.clone()).registered_status_notifier_items_changed(&emitter).await?;
                    }
                    changed |= !lost.is_empty();
                }
            }
            event=watchers.next()=> {
                let Some(event)=event else { break };
                let msg=event?;
                if msg.header().member().is_some_and(|s| s.as_str().starts_with("StatusNotifierItem")) {changed=true;}
            }
            event=icons.next()=> {
                let Some(event)=event else { break };
                let msg=event?;
                if msg.header().sender().is_some_and(|s| registry.lock().unwrap().values().any(|o| o==s.as_str())) {
                    changed=true;
                }
            }
            _=tokio::time::sleep_until(next_refresh),if changed=> {
                let entries=read_registry(&bus,&registry,local).await;
                changed=false;
                if last.as_ref()!=Some(&entries) {
                    last=Some(entries.clone());
                    if out.send(Msg::Items(entries)).await.is_err() {break;}
                }
                next_refresh = tokio::time::Instant::now() + Duration::from_millis(125);
            }
        }
    }
    Ok(())
}

fn stream() -> impl Stream<Item = Msg> {
    iced::stream::channel(8, async move |mut out| {
        while !out.is_closed() {
            let _ = watch(&mut out).await;
            if out.send(Msg::Items(vec![])).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
}
pub fn subscription() -> Subscription<Msg> {
    Subscription::run(stream)
}

/// A label without its mnemonic marks: "_Quit" is "Quit", "a__b" is "a_b".
fn unmarked(label: &str) -> String {
    label
        .replace("__", "\x01")
        .replace('_', "")
        .replace('\x01', "_")
        .chars()
        .filter(|c| !c.is_control())
        .take(72)
        .collect()
}
fn parse_menu(children: Vec<OwnedValue>) -> Vec<Entry> {
    let mut rows: Vec<Entry> = children
        .into_iter()
        .filter_map(|raw| {
            let (id, props, kids): Node = raw.try_into().ok()?;
            if !boolean(&props, "visible", true) {
                return None;
            }
            let label = unmarked(string(&props, "label"));
            let separator = string(&props, "type") == "separator";
            if label.is_empty() && !separator {
                return None;
            }
            let on = props
                .get("toggle-state")
                .and_then(|v| i32::try_from(v).ok())
                .map(|n| n == 1);
            let mark = match string(&props, "toggle-type") {
                "radio" => Some(Mark::Radio(on == Some(true))),
                "checkmark" => Some(Mark::Check(on == Some(true))),
                _ => on.filter(|on| *on).map(Mark::Check),
            };
            let bytes = |v: &OwnedValue| Vec::<u8>::try_from(v.try_clone().ok()?).ok();
            let icon = named_entry_icon(string(&props, "icon-name")).or_else(|| {
                let png = props.get("icon-data").and_then(bytes)?;
                (!png.is_empty()).then(|| Icon::Bitmap(image::Handle::from_bytes(png)))
            });
            let keys = props
                .get("shortcut")
                .and_then(|v| Vec::<Vec<String>>::try_from(v.try_clone().ok()?).ok())
                .and_then(|all| all.into_iter().next())
                .unwrap_or_default()
                .iter()
                .map(|key| match key.as_str() {
                    "Control" => "Ctrl",
                    "Super" => "⌘",
                    key => key,
                })
                .collect::<Vec<_>>()
                .join("+");
            Some(Entry {
                id,
                label,
                separator,
                enabled: boolean(&props, "enabled", true),
                sub: string(&props, "children-display") == "submenu" || !kids.is_empty(),
                mark,
                icon,
                keys,
            })
        })
        .collect();
    // Hidden entries leave separators at the ends or next to each other.
    rows.dedup_by(|b, a| a.separator && b.separator);
    if rows.last().is_some_and(|r| r.separator) {
        rows.pop();
    }
    if rows.first().is_some_and(|r| r.separator) {
        rows.remove(0);
    }
    rows
}
fn named_entry_icon(name: &str) -> Option<Icon> {
    Some(name)
        .filter(|n| !n.is_empty())
        .and_then(named)
        .map(Icon::Named)
}

async fn read_menu(proxy: &Proxy<'_>, parent: i32) -> zbus::Result<Vec<Entry>> {
    let keys = &[
        "label",
        "enabled",
        "visible",
        "type",
        "children-display",
        "toggle-state",
        "toggle-type",
        "icon-name",
        "icon-data",
        "shortcut",
    ];
    let (_, (_, _, children)): (u32, Node) =
        proxy.call("GetLayout", &(parent, 1_i32, &keys[..])).await?;
    Ok(parse_menu(children))
}

// libayatana-appindicator exposes a D-Bus menu in place of Activate. Only press
// a known "Open application" entry, never assume that the first entry is safe.
fn open_id(kind: &str, entries: &[Entry]) -> Option<i32> {
    let app = if kind.ends_with("podbag") {
        "podbag"
    } else if kind.ends_with("firecrab") {
        "firecrab"
    } else {
        return None;
    };
    entries
        .iter()
        .find(|entry| {
            if !entry.enabled || entry.separator || entry.sub {
                return false;
            }
            let label = entry.label.trim().to_lowercase();
            [
                "{} 열기",
                "{} 창 열기",
                "open {}",
                "show {}",
                "open {} window",
                "show {} window",
                "open {} desktop",
            ]
            .iter()
            .any(|pattern| label == pattern.replace("{}", app))
        })
        .map(|entry| entry.id)
}

async fn send_event(item: &Item, id: i32) -> zbus::Result<()> {
    if let Some(menu) = menu_of(item).await? {
        menu.call_method("Event", &(id, "clicked", Value::from(0_i32), 0_u32))
            .await?;
    }
    Ok(())
}

async fn sni(item: &Item) -> zbus::Result<Proxy<'_>> {
    Proxy::new(&item.bus, item.service.as_str(), item.path.as_str(), ITEM).await
}
/// An app that does not answer must not hold anything up, and its errors change nothing.
fn quiet(work: impl Future<Output = zbus::Result<()>> + Send + 'static) -> Task<Msg> {
    Task::perform(
        async move {
            let _ = timeout(Duration::from_secs(2), work).await;
        },
        |()| Msg::Ignore,
    )
}
async fn menu_of(item: &Item) -> zbus::Result<Option<Proxy<'_>>> {
    Ok(match &item.menu_path {
        Some(path) => {
            Some(Proxy::new(&item.bus, item.service.as_str(), path.as_str(), MENU).await?)
        }
        None => None,
    })
}
/// `at` is where the click happened, for apps that place a window of their own.
async fn request(
    seq: u64,
    item: Item,
    trail: Trail,
    open: bool,
    at: (i32, i32),
) -> zbus::Result<Msg> {
    let sni = sni(&item).await?;
    let app_menu = item.path.starts_with("/org/ayatana/")
        || item.path.starts_with("/org/kde/StatusNotifierItem/") && item.only_menu;
    if open && !app_menu && !item.only_menu && sni.call_method("Activate", &at).await.is_ok() {
        return Ok(Msg::Close);
    }
    let rows = {
        let Some(menu) = menu_of(&item).await? else {
            sni.call_method("ContextMenu", &at).await?;
            return Ok(Msg::Close);
        };
        let parent = trail.last().map_or(0, |(id, _)| *id);
        let _ = timeout(
            Duration::from_millis(280),
            menu.call_method("AboutToShow", &(parent,)),
        )
        .await;
        read_menu(&menu, parent).await?
    };
    if open && let Some(id) = open_id(&item.kind, &rows) {
        send_event(&item, id).await?;
        return Ok(Msg::Close);
    }
    drop(sni);
    Ok(Msg::Layout(seq, item, trail, rows))
}
/// Answers a click, then keeps an opened menu up to date until it is closed.
async fn session(
    seq: u64,
    item: Item,
    trail: Trail,
    open: bool,
    at: (i32, i32),
    mut out: mpsc::Sender<Msg>,
) -> zbus::Result<()> {
    let limit = Duration::from_secs(2);
    let mut changes = None;
    if let Some(path) = &item.menu_path {
        let rule = format!(
            "type='signal',sender='{}',path='{path}',interface='{MENU}'",
            item.service
        );
        changes = Some(MessageStream::for_match_rule(rule.as_str(), &item.bus, Some(32)).await?);
    }
    let Ok(answer) = timeout(limit, request(seq, item.clone(), trail.clone(), open, at)).await
    else {
        return Ok(());
    };
    let answer = answer?;
    let shown = match &answer {
        Msg::Layout(.., rows) => Some(rows.clone()),
        _ => None,
    };
    let _ = out.send(answer).await;
    let (Some(mut shown), Some(mut changes), Some(menu)) = (shown, changes, menu_of(&item).await?)
    else {
        return Ok(());
    };
    let parent = trail.last().map_or(0, |(id, _)| *id);
    while let Some(Ok(signal)) = changes.next().await {
        let asked = signal.header().member().map(|m| m.to_string());
        if asked.as_deref() == Some("ItemActivationRequested") {
            continue;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        while let Some(Some(_)) = changes.next().now_or_never() {}
        // No AboutToShow here: some apps answer it with another change.
        if let Ok(Ok(rows)) = timeout(limit, read_menu(&menu, parent)).await
            && rows != shown
        {
            shown = rows.clone();
            let next = Msg::Layout(seq, item.clone(), trail.clone(), rows);
            if out.send(next).await.is_err() {
                break;
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Tray {
    entries: Vec<Item>,
    menu: Option<(Item, Trail, Vec<Entry>)>,
    /// The panel lists every icon.
    folded: bool,
    serial: u64,
    session: Option<Handle>,
    wheel: Wheel,
    /// What the panel showed when it was closed, so that the same click does not open it again.
    left: Option<(Option<Item>, Instant)>,
    output: String,
    /// Where the last click on an icon was, as seen from that monitor.
    at: Option<(i32, i32)>,
}

impl Tray {
    pub fn new() -> Self {
        Self::default()
    }
    /// Remember which monitor and place a click came from.
    pub fn place(&mut self, output: String, at: (i32, i32)) {
        self.output = output;
        self.at = Some(at);
    }
    pub fn output(&self) -> &str {
        &self.output
    }
    /// Distance from the right edge that puts a panel under the clicked icon.
    pub fn margin(&self, screen: u32, width: f32, gap: i32) -> i32 {
        let Some((x, _)) = self.at else { return gap };
        let room = screen as i32 - width.ceil() as i32 - gap;
        (screen as i32 - x - (width / 2.) as i32).clamp(gap.min(room).max(0), room.max(gap))
    }

    fn load(&mut self, item: Item, trail: Trail, open: bool) -> Task<Msg> {
        self.serial += 1;
        let (serial, at) = (self.serial, self.at.unwrap_or_default());
        let answers = iced::stream::channel(4, async move |out| {
            let _ = session(serial, item, trail, open, at, out).await;
        });
        let (task, handle) = Task::stream(answers).abortable();
        self.session = Some(handle.abort_on_drop());
        task
    }
    /// The second half of a click that already closed this very panel.
    fn just_left(&mut self, item: Option<&Item>) -> bool {
        self.left.take().is_some_and(|(old, at)| {
            at.elapsed() < Duration::from_millis(350)
                && match (&old, item) {
                    (Some(a), Some(b)) => a.is(b),
                    (None, None) => true,
                    _ => false,
                }
        })
    }
    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Items(items) => {
                self.entries = items;
                let lost = match &self.menu {
                    Some((shown, ..)) => !self.entries.iter().any(|item| item.is(shown)),
                    None => self.folded && self.entries.is_empty(),
                };
                if lost {
                    return Task::done(Msg::Close);
                }
            }
            Msg::Fold => {
                if self.folded {
                    return Task::done(Msg::Close);
                }
                if !self.just_left(None) {
                    self.menu = None;
                    self.folded = true;
                    return Task::done(Msg::ShowMenu);
                }
            }
            Msg::List => {
                self.menu = None;
                self.session = None;
                self.serial += 1;
            }
            Msg::Open(item) => {
                if self.shows(&item) {
                    return Task::done(Msg::Close);
                }
                if !self.just_left(Some(&item)) {
                    return self.load(item, vec![], true);
                }
            }
            Msg::Context(item, trail) => {
                if trail.is_empty() {
                    if self.shows(&item) && self.menu.as_ref().is_some_and(|m| m.1.is_empty()) {
                        return Task::done(Msg::Close);
                    }
                    if self.just_left(Some(&item)) {
                        return Task::none();
                    }
                }
                return self.load(item, trail, false);
            }
            Msg::Second(item) => {
                let at = self.at.unwrap_or_default();
                return quiet(async move {
                    sni(&item)
                        .await?
                        .call_method("SecondaryActivate", &at)
                        .await?;
                    Ok(())
                });
            }
            Msg::Wheel(item, delta) => {
                let (across, down) = self.wheel.turn(delta, Instant::now());
                if (across, down) != (0, 0) {
                    return quiet(async move {
                        let sni = sni(&item).await?;
                        for (steps, way) in [(down, "vertical"), (across, "horizontal")] {
                            for _ in 0..steps.abs() {
                                sni.call_method("Scroll", &(steps.signum(), way)).await?;
                            }
                        }
                        Ok(())
                    });
                }
            }
            Msg::Layout(seq, item, trail, entries) if seq == self.serial => {
                self.menu = Some((item, trail, entries));
                return Task::done(Msg::ShowMenu);
            }
            Msg::Press(item, id) => {
                return Task::batch([
                    Task::done(Msg::Close),
                    quiet(async move { send_event(&item, id).await }),
                ]);
            }
            Msg::Close => {
                let menu = self.menu.take().map(|(item, ..)| item);
                if menu.is_some() || self.folded {
                    self.left = Some((menu.filter(|_| !self.folded), Instant::now()));
                }
                self.folded = false;
                self.session = None;
                self.serial += 1;
            }
            _ => {}
        }
        Task::none()
    }
    fn shows(&self, item: &Item) -> bool {
        self.menu.as_ref().is_some_and(|(shown, ..)| shown.is(item))
    }

    // ---- views -----------------------------------------------------------------
    fn icon<'a>(item: &Item, size: f32) -> Element<'a, Msg> {
        let icon = item.icon.view(size);
        if !item.alert {
            return icon;
        }
        let dot = container(space())
            .width(7)
            .height(7)
            .style(|theme: &iced::Theme| container::Style {
                background: Some(ui::Tone::of(theme).accent.into()),
                border: border::rounded(4),
                ..Default::default()
            });
        stack![icon, container(dot).align_right(size)].into()
    }
    /// Everything a pointer can do with an icon besides a plain click.
    fn handles<'a>(item: &Item, body: impl Into<Element<'a, Msg>>) -> Area<'a> {
        let wheel = item.clone();
        mouse_area(body)
            // On release: the press takes the keyboard from an open menu, which closes that first.
            .on_right_release(Msg::Context(item.clone(), vec![]))
            .on_middle_press(Msg::Second(item.clone()))
            .on_scroll(move |delta| Msg::Wheel(wheel.clone(), delta))
    }
    fn hint<'a>(area: Area<'a>, what: &str, words: &str) -> Element<'a, Msg> {
        area.on_enter(Msg::Hint(what.into(), Some(words.into())))
            .on_exit(Msg::Hint(what.into(), None))
            .into()
    }
    /// The icons in the bar. A narrow bar has room for a single button that lists them.
    pub fn view(&self, narrow: bool) -> Element<'_, Msg> {
        let button = |icon: Element<'static, Msg>, message| {
            button(container(icon).center_y(Fill))
                .height(30)
                .padding([0, 6])
                .style(ui::ghost)
                .on_press(message)
        };
        if narrow && self.entries.len() > 1 {
            let more = button(ui::icon(g::DOWN, 18.).into(), Msg::Fold);
            return Self::hint(mouse_area(more), "tray", "실행 중인 앱");
        }
        let mut icons = row![].align_y(Center);
        for item in &self.entries {
            let open = button(Self::icon(item, 18.), Msg::Open(item.clone()));
            let what = format!("{}{}", item.service, item.path);
            icons = icons.push(Self::hint(Self::handles(item, open), &what, &item.words));
        }
        icons.into()
    }
    pub fn menu(&self) -> Element<'_, Msg> {
        let Some((item, trail, entries)) = &self.menu else {
            let mut list = column![];
            for item in &self.entries {
                let parts = row![Self::icon(item, 18.), label(fit(&item.title, 14.5, 1))];
                let open = line(parts, Some(Msg::Open(item.clone())));
                list = list.push(Self::handles(item, open));
            }
            return scroll(list);
        };
        let mut list = column![];
        let back = match trail.split_last() {
            Some(((_, name), rest)) => Some((name, Msg::Context(item.clone(), rest.to_vec()))),
            None => self.folded.then_some((&item.title, Msg::List)),
        };
        if let Some((name, message)) = back {
            let name = text(fit(name, 14., 1)).size(14).font(ui::MEDIUM);
            list = list
                .push(line(
                    row![ui::icon(g::LEFT, 18.).width(18), name],
                    Some(message),
                ))
                .push(container(ui::divider()).padding([4, 10]));
        }
        // One empty column for all, so that the words line up.
        let lead = entries.iter().any(|e| e.mark.is_some() || e.icon.is_some());
        for entry in entries {
            if entry.separator {
                list = list.push(container(ui::divider()).padding([4, 10]));
                continue;
            }
            let mut parts = row![];
            if lead {
                let sign: Element<'_, Msg> = match (entry.mark, &entry.icon) {
                    (Some(Mark::Check(true)), _) => ui::icon(g::CHECK, 16.).into(),
                    (Some(Mark::Radio(true)), _) => ui::icon(DOT, 16.).into(),
                    (None, Some(icon)) => icon.view(16.),
                    _ => space().into(),
                };
                parts = parts.push(container(sign).center_x(18));
            }
            let room = 16.2 - if lead { 1.9 } else { 0. } - entry.keys.len() as f32 * 0.55;
            parts = parts.push(label(fit(&entry.label, room, 1)));
            if !entry.keys.is_empty() {
                parts = parts.push(text(&entry.keys).size(12.5).style(ui::dim));
            }
            let action = if entry.sub {
                parts = parts.push(ui::icon(g::RIGHT, 17.).style(ui::dim));
                let mut next = trail.clone();
                next.push((entry.id, entry.label.clone()));
                Msg::Context(item.clone(), next)
            } else {
                Msg::Press(item.clone(), entry.id)
            };
            list = list.push(line(parts, entry.enabled.then_some(action)));
        }
        if entries.is_empty() {
            list = list.push(
                container(text("메뉴가 없습니다").size(13).style(ui::dim))
                    .center_x(Fill)
                    .center_y(34),
            );
        }
        scroll(list)
    }
}
const DOT: &str = "\u{f09de}";
type Area<'a> = MouseArea<'a, Msg>;
fn line<'a>(parts: Row<'a, Msg>, message: Option<Msg>) -> button::Button<'a, Msg> {
    button(parts.align_y(Center).spacing(8).height(Fill))
        .height(34)
        .width(Fill)
        .padding([0, 10])
        .style(ui::ghost)
        .on_press_maybe(message)
}
fn label<'a>(words: String) -> Element<'a, Msg> {
    text(words)
        .size(14)
        .wrapping(text::Wrapping::None)
        .width(Fill)
        .into()
}
fn scroll<'a>(list: Column<'a, Msg>) -> Element<'a, Msg> {
    container(ui::scrolling(list.width(Fill)))
        .max_height(560)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handles_name_and_object_path_registration() {
        assert_eq!(
            endpoint("org.test.Item"),
            ("org.test.Item", "/StatusNotifierItem")
        );
        assert_eq!(endpoint(":1.293/org/app/Icon"), (":1.293", "/org/app/Icon"));
    }

    #[test]
    fn only_confirmed_application_entries_are_activated() {
        let row = |id, label: &str, enabled| Entry {
            id,
            label: label.into(),
            enabled,
            separator: false,
            sub: false,
            mark: None,
            icon: None,
            keys: String::new(),
        };
        let rows = vec![
            row(1, "podbag 종료", true),
            row(2, "Open Podbag", false),
            row(3, "터미널 대시보드 열기", true),
            row(4, "Firecrab 창 열기", true),
            row(5, "podbag 열기", true),
        ];
        assert_eq!(open_id("tray-icon tray app podbag", &rows), Some(5));
        assert_eq!(open_id("firecrab", &rows), Some(4));
        assert_eq!(open_id("podbag", &rows[..3]), None);
        assert_eq!(open_id("unknown", &rows), None);
    }

    fn props<const N: usize>(all: [(&str, Value<'_>); N]) -> Props {
        all.into_iter()
            .map(|(k, v)| (k.to_owned(), OwnedValue::try_from(v).unwrap()))
            .collect()
    }

    #[test]
    fn menus_keep_marks_and_lose_stray_separators() {
        let node = |id: i32, attrs: Props| {
            OwnedValue::try_from(Value::from((id, attrs, Vec::<OwnedValue>::new()))).unwrap()
        };
        let line = || props([("type", "separator".into())]);
        let rows = parse_menu(vec![
            node(1, line()),
            node(
                2,
                props([
                    ("label", "_Fast__mode".into()),
                    ("toggle-type", "radio".into()),
                    ("toggle-state", 1_i32.into()),
                    ("shortcut", vec![vec!["Control", "F"]].into()),
                ]),
            ),
            node(3, line()),
            node(
                4,
                props([("label", "hidden".into()), ("visible", false.into())]),
            ),
            node(5, line()),
            node(
                6,
                props([
                    ("label", "More".into()),
                    ("children-display", "submenu".into()),
                    ("toggle-state", (-1_i32).into()),
                    ("enabled", false.into()),
                ]),
            ),
            node(7, line()),
        ]);
        let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, [2, 3, 6]);
        assert_eq!(rows[0].label, "Fast_mode");
        assert_eq!(rows[0].mark, Some(Mark::Radio(true)));
        assert_eq!(rows[0].keys, "Ctrl+F");
        assert!(rows[1].separator);
        assert!(rows[2].sub && !rows[2].enabled && rows[2].mark.is_none());
    }

    #[test]
    fn tooltips_are_the_words_of_the_app() {
        let tip = |title: &str, body: &str| {
            words_of(&props([(
                "ToolTip",
                (
                    "",
                    Vec::<(i32, i32, Vec<u8>)>::new(),
                    title.to_owned(),
                    body.to_owned(),
                )
                    .into(),
            )]))
        };
        assert_eq!(
            tip("<b>Sync</b>", "3 files &amp; 1 folder<br/>2 min").as_deref(),
            Some("Sync\n3 files & 1 folder\n2 min")
        );
        assert_eq!(tip("Same", "Same").as_deref(), Some("Same"));
        assert_eq!(tip("", " "), None);
        assert_eq!(words_of(&props([("ToolTip", "wrong type".into())])), None);
    }

    #[test]
    fn bundled_icons_come_before_the_bitmap_and_the_app_icon() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().to_str().unwrap();
        for (path, name) in [
            ("hicolor/16x16/status", "busy.png"),
            ("hicolor/48x48/status", "busy.png"),
            ("hicolor/48x48/status", "busy-old.png"),
            ("flat", "idle.png"),
            ("flat", "idle.svg"),
            ("flat", "idle.txt"),
        ] {
            std::fs::create_dir_all(root.path().join(path)).unwrap();
            std::fs::write(root.path().join(path).join(name), b"").unwrap();
        }
        let at =
            |name| bundled(folder, name).map(|p| p.strip_prefix(root.path()).unwrap().to_owned());
        assert_eq!(at("busy"), Some("hicolor/48x48/status/busy.png".into()));
        assert_eq!(at("idle"), Some("flat/idle.svg".into()));
        assert_eq!(at("missing"), None);
        assert_eq!(at("../flat/idle"), None);
        assert_eq!(bundled("/usr/share/icons", "folder"), None);
        assert_eq!(bundled("flat", "idle"), None);

        let bitmap = || Value::from(vec![(1_i32, 1_i32, vec![255_u8, 1, 2, 3])]);
        let icon = |attention, mut p: Props| icon_of(&mut p, attention, "Title", "no-such-kind");
        let all = |name: &'static str| {
            props([
                ("IconThemePath", folder.to_owned().into()),
                ("IconName", name.into()),
                ("IconPixmap", bitmap()),
            ])
        };
        assert!(matches!(icon(false, all("busy")), (Icon::Named(_), false)));
        assert!(matches!(
            icon(false, all("missing")),
            (Icon::Bitmap(_), false)
        ));
        // Without an icon for it, attention is shown by a dot.
        assert!(matches!(icon(true, all("busy")), (Icon::Named(_), true)));
        let mut calling = all("busy");
        calling.extend(props([("AttentionIconPixmap", bitmap())]));
        assert!(matches!(icon(true, calling), (Icon::Bitmap(_), false)));
        assert_eq!(icon(false, Props::new()).0, Icon::Initial("T".into()));
    }

    #[test]
    fn images_are_compared_by_content() {
        let image = |v| {
            pixmap(
                Value::from(vec![(1_i32, 1_i32, vec![255_u8, v, 2, 3])])
                    .try_into()
                    .unwrap(),
            )
        };
        assert_eq!(image(1), image(1));
        assert_ne!(image(1), image(2));
    }

    #[test]
    fn a_wheel_click_is_one_step_and_touchpads_add_up() {
        let (mut wheel, now) = (Wheel::default(), Instant::now());
        let later = |ms| now + Duration::from_millis(ms);
        let pixels = |x, y| ScrollDelta::Pixels { x, y };
        assert_eq!(
            wheel.turn(ScrollDelta::Lines { x: 0., y: 1.4 }, now),
            (0, -1)
        );
        assert_eq!(wheel.turn(pixels(0., 60.), later(1)), (0, 0));
        assert_eq!(
            wheel.turn(ScrollDelta::Lines { x: 0., y: -1. }, later(40)),
            (0, 1)
        );
        assert_eq!(wheel.turn(pixels(0., -15.), later(400)), (0, 0));
        assert_eq!(wheel.turn(pixels(0., -15.), later(410)), (0, 0));
        assert_eq!(wheel.turn(pixels(0., -15.), later(420)), (0, 1));
        assert_eq!(wheel.turn(pixels(-85., 5.), later(430)), (2, 0));
    }

    #[test]
    fn menus_open_under_their_icon_and_stay_on_screen() {
        let mut tray = Tray::new();
        assert_eq!(tray.margin(1440, 264., 16), 16);
        for (x, screen, right) in [
            (1000, 1440, 308),
            (1430, 1440, 16),
            (20, 1440, 1160),
            (100, 200, 0),
        ] {
            tray.place("winit".into(), (x, 47));
            assert_eq!(tray.margin(screen, 264., 16), right, "{x} of {screen}");
        }
    }

    #[test]
    fn newer_apps_come_last() {
        let mut owners = [":1.100", ":1.9", ":1.23"];
        owners.sort_by_key(|o| seniority(o));
        assert_eq!(owners, [":1.9", ":1.23", ":1.100"]);
    }

    struct Sample;
    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Sample {
        #[zbus(property)]
        fn id(&self) -> &str {
            "test-indicator"
        }
        #[zbus(property)]
        fn title(&self) -> &str {
            "Test"
        }
        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }
        #[zbus(property)]
        fn menu(&self) -> ObjectPath<'_> {
            ObjectPath::try_from("/Menu").unwrap()
        }
        fn activate(&self, _x: i32, _y: i32) {}
    }

    struct SampleMenu(Arc<std::sync::atomic::AtomicI32>);
    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl SampleMenu {
        fn get_layout(&self, parent: i32, _depth: i32, _keys: Vec<String>) -> (u32, Node) {
            let mut attrs = Props::new();
            attrs.insert(
                "label".into(),
                OwnedValue::try_from(Value::from("Open Podbag")).unwrap(),
            );
            let child = OwnedValue::try_from(Value::from((7_i32, attrs, Vec::<OwnedValue>::new())))
                .unwrap();
            (1, (parent, Props::new(), vec![child]))
        }
        fn about_to_show(&self, _parent: i32) -> bool {
            false
        }
        fn event(&self, id: i32, event: &str, _payload: Value<'_>, _time: u32) {
            if event == "clicked" {
                self.0.store(id, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires an isolated dbus-run-session and NIRI_TRAY_TEST=1"]
    async fn watcher_handoff() {
        assert_eq!(std::env::var("NIRI_TRAY_TEST").as_deref(), Ok("1"));
        let old = Connection::session().await.unwrap();
        old.object_server()
            .at(PATH, Watcher(Registry::default()))
            .await
            .unwrap();
        old.request_name(WATCHER).await.unwrap();
        let app = Connection::session().await.unwrap();
        app.object_server().at("/Test", Sample).await.unwrap();
        let clicked = Arc::new(std::sync::atomic::AtomicI32::new(-1));
        app.object_server()
            .at("/Menu", SampleMenu(clicked.clone()))
            .await
            .unwrap();
        let proxy = Proxy::new(&app, WATCHER, PATH, WATCHER).await.unwrap();
        proxy
            .call_method("RegisterStatusNotifierItem", &("/Test",))
            .await
            .unwrap();
        let messages = stream();
        iced::futures::pin_mut!(messages);
        let first = timeout(Duration::from_secs(3), messages.next())
            .await
            .unwrap()
            .unwrap();
        let Msg::Items(before) = first else {
            panic!("missing initial tray roster")
        };
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].path, "/Test");
        assert!(matches!(
            request(0, before[0].clone(), vec![], true, (0, 0)).await,
            Ok(Msg::Close)
        ));
        let Msg::Layout(_, _, _, rows) = request(2, before[0].clone(), vec![], false, (0, 0))
            .await
            .unwrap()
        else {
            panic!("missing app menu")
        };
        assert_eq!(open_id("podbag", &rows), Some(7));
        send_event(&before[0], rows[0].id).await.unwrap();
        assert_eq!(clicked.load(std::sync::atomic::Ordering::SeqCst), 7);
        assert!(old.release_name(WATCHER).await.unwrap());
        // Nothing changed for the user, so nothing is announced; the name moves over quietly.
        let quiet = timeout(Duration::from_secs(1), messages.next()).await;
        assert!(quiet.is_err());
        let owner = fdo::DBusProxy::new(&app)
            .await
            .unwrap()
            .get_name_owner(WATCHER.try_into().unwrap())
            .await
            .unwrap();
        assert_eq!(
            owner.as_str(),
            before[0].bus.unique_name().unwrap().as_str()
        );
        app.object_server().at("/Later", Sample).await.unwrap();
        proxy
            .call_method("RegisterStatusNotifierItem", &("/Later",))
            .await
            .unwrap();
        let fresh = timeout(Duration::from_secs(3), messages.next())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(fresh,Msg::Items(ref items) if items.len()==2));
        drop(proxy);
        app.close().await.unwrap();
        let last = timeout(Duration::from_secs(3), messages.next())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(last,Msg::Items(ref items) if items.is_empty()));
    }
}
