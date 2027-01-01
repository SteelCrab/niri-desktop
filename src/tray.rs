//! StatusNotifier host and D-Bus menus. Stay a host while another desktop owns
//! the watcher, taking over only after it releases the bus name.
use iced::{
    Alignment::Center,
    Element,
    Length::Fill,
    Subscription, Task,
    futures::{SinkExt, Stream, StreamExt, channel::mpsc, future::join_all},
    widget::{
        button, column, container, image, mouse_area, row, rule, scrollable, svg, text, tooltip,
    },
};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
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

#[derive(Debug, Clone)]
pub struct Item {
    bus: Connection,
    service: String,
    path: String,
    menu_path: Option<String>,
    title: String,
    kind: String,
    icon: Icon,
    only_menu: bool,
}

#[derive(Debug, Clone)]
pub struct Entry {
    id: i32,
    label: String,
    enabled: bool,
    separator: bool,
    sub: bool,
    checked: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum Msg {
    ShowMenu,
    Close,
    Items(Vec<Item>),
    Open(Item),
    Context(Item, Vec<i32>),
    Layout(u64, Item, Vec<i32>, Vec<Entry>),
    Press(Item, i32),
    Ignore,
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
    let images: Vec<(i32, i32, Vec<u8>)> = raw.try_into().ok()?;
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
    let kind = string(&props, "Id").to_lowercase();
    let title = if kind.ends_with("podbag") {
        "Podbag".to_owned()
    } else if kind.ends_with("firecrab") {
        "Firecrab".to_owned()
    } else {
        string(&props, "Title")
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
    let attention = status == "NeedsAttention";
    let key = if attention && !string(&props, "AttentionIconName").is_empty() {
        "AttentionIconName"
    } else {
        "IconName"
    };
    let icon_name = string(&props, key);
    let icon = crate::dock::icon_for(icon_name)
        .or_else(|| crate::dock::icon_for(&format!("{}-desktop", title.to_lowercase())))
        .or_else(|| crate::dock::icon_for(&kind))
        .map(Icon::Named)
        .or_else(|| {
            props
                .remove(if attention {
                    "AttentionIconPixmap"
                } else {
                    "IconPixmap"
                })
                .and_then(pixmap)
        })
        .unwrap_or_else(|| {
            Icon::Initial(title.chars().next().unwrap_or('•').to_uppercase().collect())
        });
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
        title,
        kind,
        icon,
        only_menu: boolean(&props, "ItemIsMenu", false),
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
    let entries: Vec<_> = registry.lock().unwrap().keys().take(80).cloned().collect();
    join_all(
        entries
            .iter()
            .map(|id| timeout(Duration::from_millis(800), get_item(bus, id))),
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
                if out.send(Msg::Items(entries)).await.is_err() {break;}
                changed=false;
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

fn parse_menu(children: Vec<OwnedValue>) -> Vec<Entry> {
    children
        .into_iter()
        .filter_map(|raw| {
            let (id, props, kids): Node = raw.try_into().ok()?;
            if !boolean(&props, "visible", true) {
                return None;
            }
            let label = string(&props, "label")
                .replace("__", "\x01")
                .replace('_', "")
                .replace('\x01', "_")
                .chars()
                .filter(|c| !c.is_control())
                .take(72)
                .collect::<String>();
            let separator = string(&props, "type") == "separator";
            if label.is_empty() && !separator {
                return None;
            }
            Some(Entry {
                id,
                label,
                separator,
                enabled: boolean(&props, "enabled", true),
                sub: string(&props, "children-display") == "submenu" || !kids.is_empty(),
                checked: props
                    .get("toggle-state")
                    .and_then(|v| i32::try_from(v).ok())
                    .map(|n| n == 1),
            })
        })
        .collect()
}

async fn read_menu(proxy: &Proxy<'_>, parent: i32) -> zbus::Result<Vec<Entry>> {
    let keys = &[
        "label",
        "enabled",
        "visible",
        "type",
        "children-display",
        "toggle-state",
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
    if let Some(path) = &item.menu_path {
        let menu = Proxy::new(&item.bus, item.service.as_str(), path.as_str(), MENU).await?;
        menu.call_method("Event", &(id, "clicked", Value::from(0_i32), 0_u32))
            .await?;
    }
    Ok(())
}

async fn request(seq: u64, item: Item, stack: Vec<i32>, open: bool) -> zbus::Result<Msg> {
    let sni = Proxy::new(&item.bus, item.service.as_str(), item.path.as_str(), ITEM).await?;
    let app_menu = item.path.starts_with("/org/ayatana/")
        || item.path.starts_with("/org/kde/StatusNotifierItem/") && item.only_menu;
    if open
        && !app_menu
        && !item.only_menu
        && sni.call_method("Activate", &(0_i32, 0_i32)).await.is_ok()
    {
        return Ok(Msg::Ignore);
    }
    let Some(path) = &item.menu_path else {
        sni.call_method("ContextMenu", &(0_i32, 0_i32)).await?;
        return Ok(Msg::Ignore);
    };
    let parent = stack.last().copied().unwrap_or(0);
    let rows = {
        let menu = Proxy::new(&item.bus, item.service.as_str(), path.as_str(), MENU).await?;
        let _ = timeout(
            Duration::from_millis(280),
            menu.call_method("AboutToShow", &(parent,)),
        )
        .await;
        read_menu(&menu, parent).await?
    };
    if open && let Some(id) = open_id(&item.kind, &rows) {
        send_event(&item, id).await?;
        return Ok(Msg::Ignore);
    }
    drop(sni);
    Ok(Msg::Layout(seq, item, stack, rows))
}

#[derive(Default)]
pub struct Tray {
    entries: Vec<Item>,
    menu: Option<(Item, Vec<i32>, Vec<Entry>)>,
    serial: u64,
}

impl Tray {
    pub fn new() -> Self {
        Self::default()
    }

    fn load(&mut self, item: Item, stack: Vec<i32>, open: bool) -> Task<Msg> {
        self.serial += 1;
        let serial = self.serial;
        Task::perform(
            async move {
                timeout(Duration::from_secs(2), request(serial, item, stack, open))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(Msg::Ignore)
            },
            |msg| msg,
        )
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Items(items) => {
                self.entries = items;
                if self.menu.as_ref().is_some_and(|(selected, _, _)| {
                    !self
                        .entries
                        .iter()
                        .any(|item| item.service == selected.service && item.path == selected.path)
                }) {
                    self.menu = None;
                    return Task::done(Msg::Close);
                }
            }
            Msg::Open(item) => return self.load(item, vec![], true),
            Msg::Context(item, stack) => return self.load(item, stack, false),
            Msg::Layout(seq, item, stack, entries) if seq == self.serial => {
                let root = self.menu.is_none();
                self.menu = Some((item, stack, entries));
                if root {
                    return Task::done(Msg::ShowMenu);
                }
            }
            Msg::Press(item, id) => {
                self.menu = None;
                self.serial += 1;
                return Task::batch([
                    Task::done(Msg::Close),
                    Task::perform(
                        async move {
                            let _ = timeout(Duration::from_secs(2), send_event(&item, id)).await;
                        },
                        |_| Msg::Ignore,
                    ),
                ]);
            }
            Msg::Close => {
                self.menu = None;
                self.serial += 1;
            }
            _ => {}
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let mut icons = row![].spacing(2).align_y(Center);
        for item in &self.entries {
            let icon: Element<'_, Msg> = match &item.icon {
                Icon::Named(file) if file.extension().is_some_and(|ext| ext == "svg") => {
                    svg(svg::Handle::from_path(file))
                        .width(18)
                        .height(18)
                        .into()
                }
                Icon::Named(file) => image(file.clone()).width(18).height(18).into(),
                Icon::Bitmap(handle) => image(handle.clone()).width(18).height(18).into(),
                Icon::Initial(initial) => text(initial).size(14).center().width(18).into(),
            };
            let button = button(container(icon).center_x(20).center_y(20))
                .padding(3)
                .style(button::text)
                .on_press(Msg::Open(item.clone()));
            let area = mouse_area(button).on_right_press(Msg::Context(item.clone(), vec![]));
            icons = icons.push(
                tooltip(area, text(&item.title).size(12), tooltip::Position::Bottom)
                    .style(container::bordered_box),
            );
        }
        icons.into()
    }

    pub fn menu(&self) -> Element<'_, Msg> {
        let Some((item, stack, entries)) = &self.menu else {
            return column![].into();
        };
        let mut header = row![].spacing(6).align_y(Center);
        if !stack.is_empty() {
            let mut parent = stack.clone();
            parent.pop();
            header = header.push(
                button("‹")
                    .style(button::subtle)
                    .on_press(Msg::Context(item.clone(), parent)),
            );
        }
        header = header
            .push(text(&item.title).size(16).width(Fill))
            .push(button("×").style(button::subtle).on_press(Msg::Close));
        let mut list = column![].spacing(4);
        for entry in entries {
            if entry.separator {
                list = list.push(container(rule::horizontal(1)).padding([4, 0]));
                continue;
            }
            let mut line = row![].spacing(6).align_y(Center);
            if let Some(checked) = entry.checked {
                line = line.push(text(if checked { "✓" } else { " " }).size(14).width(14));
            }
            line = line.push(text(&entry.label).size(13).width(Fill));
            let action = if entry.sub {
                line = line.push(text("›").size(16));
                let mut next = stack.clone();
                next.push(entry.id);
                Msg::Context(item.clone(), next)
            } else {
                Msg::Press(item.clone(), entry.id)
            };
            list = list.push(
                button(line)
                    .padding([7, 9])
                    .width(Fill)
                    .style(button::text)
                    .on_press_maybe(entry.enabled.then_some(action)),
            );
        }
        if entries.is_empty() {
            list = list.push(text("표시할 메뉴가 없습니다.").size(13));
        }
        column![header, scrollable(list).height(Fill).width(Fill)]
            .spacing(8)
            .width(Fill)
            .height(Fill)
            .into()
    }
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
            checked: None,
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
            request(0, before[0].clone(), vec![], true).await,
            Ok(Msg::Ignore)
        ));
        let Msg::Layout(_, _, _, rows) =
            request(2, before[0].clone(), vec![], false).await.unwrap()
        else {
            panic!("missing app menu")
        };
        assert_eq!(open_id("podbag", &rows), Some(7));
        send_event(&before[0], rows[0].id).await.unwrap();
        assert_eq!(clicked.load(std::sync::atomic::Ordering::SeqCst), 7);
        assert!(old.release_name(WATCHER).await.unwrap());
        let next = timeout(Duration::from_secs(3), messages.next())
            .await
            .unwrap()
            .unwrap();
        let Msg::Items(after) = next else {
            panic!("missing tray handoff")
        };
        assert_eq!(after.len(), 1);
        assert_eq!(before[0].path, after[0].path);
        let owner = fdo::DBusProxy::new(&app)
            .await
            .unwrap()
            .get_name_owner(WATCHER.try_into().unwrap())
            .await
            .unwrap();
        assert_eq!(owner.as_str(), after[0].bus.unique_name().unwrap().as_str());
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
