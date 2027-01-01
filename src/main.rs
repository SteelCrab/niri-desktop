mod appearance;
mod calendar;
mod control;
mod dimmer;
mod dock;
mod guide;
mod install;
mod ipc;
mod network;
mod settings;
mod tray;

use iced::{
    Alignment, Element, Fill, Font, Subscription, Task, Theme,
    keyboard::{self, Key, key::Named},
    widget::{button, column, container, row, space, stack, text},
    window::Id,
};
use iced_layershell::{
    daemon,
    reexport::{Anchor, KeyboardInteractivity as Keyboard, Layer, NewLayerShellSettings},
    settings::{LayerShellSettings, Settings, StartMode},
    to_layer_message,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::net::UnixDatagram,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Panel {
    Bar,
    Dock,
    Wallpaper,
    Control,
    Settings,
    Search,
    Guide,
    Calendar,
    Editor,
    Power,
    Tray,
}

#[to_layer_message(multi)]
#[derive(Debug, Clone)]
enum Message {
    Idle,
    Start,
    Close,
    Show(Panel),
    Command(String),
    Tick,
    Frame,
    Hover(usize),
    SettingsTick,
    Spaces(Vec<ipc::Space>),
    Reload,
    Light(bool),
    Style(appearance::Msg),
    Cal(calendar::Msg),
    Tray(tray::Msg),
    Dock(dock::Msg),
    Settings(settings::Msg),
    Control(control::Msg),
    Focus(u64),
    Fullscreen,
    Lock,
    Shot,
    Restore,
    Power(&'static str),
    FocusInput,
    Resize(Id, iced::Size),
}
struct Desktop {
    panels: HashMap<Id, Panel>,
    current: Option<(Id, Panel)>,
    spaces: Vec<ipc::Space>,
    size: (u32, u32),
    scale: f32,
    style: appearance::Style,
    settings: Option<settings::Settings>,
    control: control::Control,
    dock: dock::Dock,
    cal: calendar::Calendar,
    tray: tray::Tray,
    hover: usize,
    since: Instant,
    icons: HashMap<String, Option<std::path::PathBuf>>,
    capture: bool,
    dimmer: dimmer::Dimmer,
}
// niri reports logical pixels. Its output scale already accounts for HiDPI.
fn ui_scale((width, height): (u32, u32), panel: Panel) -> f32 {
    if matches!(panel, Panel::Wallpaper | Panel::Dock) {
        return 1.;
    }
    let preferred = if width >= 3200 && height >= 1800 {
        1.4
    } else if width >= 2200 && height >= 1300 {
        1.15
    } else {
        1.
    };
    let (min_w, min_h) = match panel {
        Panel::Bar => (740., 1.),
        Panel::Calendar => (452., 670.),
        Panel::Control => (430., 660.),
        Panel::Guide => (790., 598.),
        Panel::Search => (680., 610.),
        Panel::Power => (340., 320.),
        _ => (706., 624.),
    };
    (width as f32 / min_w)
        .min(height as f32 / min_h)
        .clamp(0.68, preferred)
}
fn scale() -> f32 {
    ipc::read("settings.json")["dock_scale"]
        .as_f64()
        .unwrap_or(100.)
        .clamp(70., 160.) as f32
        / 100.
}
fn panel_style(t: &Theme) -> container::Style {
    let p = t.extended_palette();
    container::Style {
        border: iced::border::rounded(15)
            .width(1.5)
            .color(p.background.strong.color),
        background: Some(t.palette().background.into()),
        text_color: Some(t.palette().text),
        ..Default::default()
    }
}
fn frame<'a>(el: impl Into<Element<'a, Message>>, padding: u16) -> Element<'a, Message> {
    container(el)
        .width(Fill)
        .height(Fill)
        .padding(padding)
        .style(panel_style)
        .into()
}
fn later(ms: u64, m: Message) -> Task<Message> {
    Task::perform(
        async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            m
        },
        |m| m,
    )
}
impl Desktop {
    fn new() -> (Self, Task<Message>) {
        let outputs =
            serde_json::from_str::<Value>(&ipc::run("niri", &["msg", "--json", "outputs"]))
                .unwrap_or_default();
        let size = outputs
            .as_object()
            .and_then(|all| {
                all.values().find_map(|v| {
                    let o = &v["logical"];
                    Some((o["width"].as_u64()? as u32, o["height"].as_u64()? as u32))
                })
            })
            .unwrap_or((1280, 800));
        (
            Self {
                panels: Default::default(),
                current: None,
                spaces: vec![],
                size,
                scale: scale(),
                style: appearance::Style::new(),
                settings: None,
                control: control::Control::new(),
                dock: dock::Dock::new(),
                cal: calendar::Calendar::new(),
                tray: tray::Tray::new(),
                hover: 2,
                since: Instant::now(),
                icons: HashMap::new(),
                capture: false,
                dimmer: dimmer::Dimmer::new(),
            },
            Task::done(Message::Start),
        )
    }
    fn dock_size(&self) -> (u32, u32) {
        (
            (860. * self.scale)
                .round()
                .min(self.size.0.saturating_sub(28) as f32)
                .max(120.) as u32,
            (52. * self.scale).round() as u32,
        )
    }
    fn layout(&self, panel: Panel) -> NewLayerShellSettings {
        let all = Anchor::Top | Anchor::Bottom | Anchor::Right | Anchor::Left;
        let mut s = NewLayerShellSettings {
            anchor: Anchor::empty(),
            layer: Layer::Overlay,
            keyboard_interactivity: Keyboard::Exclusive,
            exclusive_zone: Some(-1),
            namespace: Some(format!("niri-desktop-{panel:?}").to_lowercase()),
            ..Default::default()
        };
        let (w, h): (u32, u32) = match panel {
            Panel::Wallpaper => {
                s.anchor = all;
                s.layer = Layer::Background;
                s.keyboard_interactivity = Keyboard::None;
                (0, 0)
            }
            Panel::Bar => {
                s.anchor = Anchor::Top | Anchor::Left | Anchor::Right;
                s.layer = Layer::Top;
                s.keyboard_interactivity = Keyboard::None;
                s.margin = Some((7, 14, 0, 14));
                s.exclusive_zone = Some(39);
                (0, 38)
            }
            Panel::Dock => {
                s.anchor = Anchor::Bottom;
                s.layer = Layer::Top;
                s.keyboard_interactivity = Keyboard::None;
                s.margin = Some((0, 0, 8, 0));
                s.exclusive_zone = Some(self.dock_size().1 as i32 + 2);
                self.dock_size()
            }
            Panel::Tray => {
                s.anchor = Anchor::Top | Anchor::Right;
                (305, 490)
            }
            Panel::Control | Panel::Power => {
                s.anchor = Anchor::Top | Anchor::Right;
                s.margin = Some((54, 16, 0, 0));
                if panel == Panel::Power {
                    (300, 238)
                } else {
                    (390, 600)
                }
            }
            Panel::Calendar => {
                s.anchor = Anchor::Top;
                s.margin = Some((54, 0, 0, 0));
                (418, 618)
            }
            Panel::Settings => (680, 600),
            Panel::Guide => (840, 566),
            Panel::Editor => {
                s.keyboard_interactivity = Keyboard::OnDemand;
                (600, 608)
            }
            Panel::Search => {
                s.anchor = Anchor::Bottom;
                s.margin = Some((0, 0, self.dock_size().1 as i32 + 16, 0));
                (700, 500)
            }
        };
        let spare = match panel {
            Panel::Tray | Panel::Calendar | Panel::Power | Panel::Control => 66,
            Panel::Search => self.dock_size().1 + 27,
            _ => 20,
        };
        let z = ui_scale(self.size, panel);
        let (w, h) = ((w as f32 * z).ceil() as u32, (h as f32 * z).ceil() as u32);
        if panel == Panel::Bar {
            s.exclusive_zone = Some(h as i32 + 2);
        }
        if matches!(
            panel,
            Panel::Tray | Panel::Control | Panel::Power | Panel::Calendar
        ) {
            let gap = (38. * ui_scale(self.size, Panel::Bar)) as i32 + 16;
            s.margin = Some((gap, if panel == Panel::Calendar { 0 } else { 16 }, 0, 0));
        }
        s.size = Some((
            w.min(self.size.0.saturating_sub(24).max(140)),
            h.min(self.size.1.saturating_sub(spare).max(90)),
        ));
        s
    }
    fn surface(&mut self, panel: Panel) -> (Id, Task<Message>) {
        let (id, t) = Message::layershell_open(self.layout(panel));
        self.panels.insert(id, panel);
        (id, t)
    }
    fn close(&mut self) -> Task<Message> {
        let Some((id, old)) = self.current.take() else {
            return Task::none();
        };
        if old == Panel::Settings {
            self.settings = None
        }
        if old == Panel::Tray {
            let _ = self.tray.update(tray::Msg::Close);
        }
        if old == Panel::Control {
            self.control.collapse()
        }
        self.panels.remove(&id);
        Task::done(Message::RemoveWindow(id))
    }
    fn show(&mut self, panel: Panel) -> Task<Message> {
        let prev = self.current.map(|v| v.1);
        let close = self.close();
        if prev == Some(panel) {
            return close;
        }
        if panel == Panel::Settings {
            self.settings = Some(settings::Settings::new())
        }
        if panel == Panel::Calendar {
            self.cal.open()
        }
        if panel == Panel::Guide {
            self.since = Instant::now()
        }
        let (id, open) = self.surface(panel);
        self.current = Some((id, panel));
        let after = match panel {
            Panel::Search => later(90, Message::FocusInput),
            Panel::Control => self.control.refresh(true).map(Message::Control),
            _ => Task::none(),
        };
        close.chain(open).chain(after)
    }
    fn dim(&mut self) -> Task<Message> {
        self.dimmer
            .set(if self.capture { 0. } else { self.control.dim() });
        Task::none()
    }
    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            ipc::subscription(),
            tray::subscription().map(Message::Tray),
            calendar::subscription(),
            iced::time::every(Duration::from_secs(3)).map(|_| Message::Tick),
            iced::event::listen_with(|e, _, id| match e {
                iced::Event::Window(iced::window::Event::Resized(size)) => {
                    Some(Message::Resize(id, size))
                }
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: Key::Named(key),
                    ..
                }) => match key {
                    Named::Escape => Some(Message::Close),
                    Named::ArrowUp => Some(Message::Dock(dock::Msg::Up)),
                    Named::ArrowDown => Some(Message::Dock(dock::Msg::Down)),
                    _ => None,
                },
                _ => None,
            }),
        ];
        match self.current.map(|v| v.1) {
            Some(Panel::Settings) => subs
                .push(iced::time::every(Duration::from_millis(250)).map(|_| Message::SettingsTick)),
            Some(Panel::Guide) if self.since.elapsed().as_secs_f32() < 2.8 => {
                subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::Frame))
            }
            _ => {}
        }
        Subscription::batch(subs)
    }
    fn update(&mut self, msg: Message) -> Task<Message> {
        use Message as M;
        let shown = self.current.map(|t| t.1);
        match msg {
            M::Start => {
                self.dimmer.set(self.control.dim());
                let mut tasks = vec![];
                for p in [Panel::Wallpaper, Panel::Bar, Panel::Dock] {
                    tasks.push(self.surface(p).1)
                }
                tasks.push(self.style.render(self.size.0, self.size.1));
                tasks.push(self.control.refresh(false).map(M::Control));
                return Task::batch(tasks);
            }
            M::Command(cmd) => {
                return match cmd.as_str() {
                    "search" => self.update(M::Dock(dock::Msg::Search)),
                    "control" => self.show(Panel::Control),
                    "settings" => self.show(Panel::Settings),
                    "calendar" => self.show(Panel::Calendar),
                    "guide" => self.show(Panel::Guide),
                    "wallpaper" => self.show(Panel::Editor),
                    "close" => self.close(),
                    "quit" => iced::exit(),
                    _ => Task::none(),
                };
            }
            M::Resize(id, size) if self.panels.get(&id) == Some(&Panel::Wallpaper) => {
                let size = (size.width as u32, size.height as u32);
                if size.0 > 0 && size.1 > 0 && self.size != size {
                    self.size = size;
                    return Task::batch([self.style.render(size.0, size.1), self.reflow()]);
                }
            }
            M::Show(p) => return self.show(p),
            M::Close => return self.close(),
            M::Reload => {
                let s = scale();
                if s != self.scale {
                    self.scale = s;
                    return self.resize_dock();
                }
            }
            M::Tick => {
                return self
                    .control
                    .refresh(shown == Some(Panel::Control))
                    .map(M::Control);
            }
            M::SettingsTick => {
                if let Some(s) = &mut self.settings {
                    s.update(settings::Msg::Tick)
                }
            }
            M::Light(light) => {
                self.style.light = light;
                self.style.recolor(true)
            }
            M::Style(m) => return self.style.update(m, self.size),
            M::Focus(id) => return ipc::action(json!({"FocusWorkspace":{"reference":{"Id":id}}})),
            M::Fullscreen => return ipc::action(json!({"FullscreenWindow":{}})),
            M::Lock => {
                ipc::spawn("swaylock", &[]);
                return self.close();
            }
            M::Power(cmd) => {
                match cmd {
                    "logout" => ipc::spawn("niri", &["msg", "action", "quit"]),
                    "poweroff" | "reboot" | "suspend" => ipc::spawn("systemctl", &[cmd]),
                    _ => {}
                }
                return self.close();
            }
            M::Tray(tray::Msg::ShowMenu) => {
                if shown != Some(Panel::Tray) {
                    return self.show(Panel::Tray);
                }
            }
            M::Tray(tray::Msg::Close) => {
                if shown == Some(Panel::Tray) {
                    return self.close();
                }
            }
            M::Tray(m) => return self.tray.update(m).map(M::Tray),
            M::Cal(m) => return self.cal.update(m, shown == Some(Panel::Calendar)),
            M::Spaces(ws) => {
                for w in &ws {
                    for app in &w.apps {
                        self.icons
                            .entry(app.clone())
                            .or_insert_with(|| dock::icon_for(app));
                    }
                }
                self.spaces = ws
            }
            M::Hover(i) => {
                self.hover = i;
                self.since = Instant::now()
            }
            M::FocusInput if shown == Some(Panel::Search) => {
                return iced::widget::operation::focus("search-input");
            }
            M::Settings(m) => match m {
                settings::Msg::Network(network::Msg::Wifi) => {
                    let open = self.show(Panel::Control);
                    return Task::batch([
                        open,
                        self.control.update(control::Msg::Wifi).map(M::Control),
                    ]);
                }
                settings::Msg::Network(network::Msg::Close) | settings::Msg::Close => {
                    return self.close();
                }
                settings::Msg::Network(n) => {
                    if let Some(panel) = &mut self.settings {
                        return panel
                            .network
                            .update(n)
                            .map(settings::Msg::Network)
                            .map(M::Settings);
                    }
                }
                settings::Msg::Tab(5) => {
                    if let Some(panel) = &mut self.settings {
                        panel.update(settings::Msg::Tab(5));
                        return panel
                            .network
                            .update(network::Msg::Refresh)
                            .map(settings::Msg::Network)
                            .map(M::Settings);
                    }
                }
                settings::Msg::Guide => return self.show(Panel::Guide),
                settings::Msg::Wallpaper => return self.show(Panel::Editor),
                _ => {
                    if let Some(s) = &mut self.settings {
                        s.update(m)
                    }
                }
            },
            M::Dock(m) => {
                use dock::Msg as D;
                return match m {
                    D::Guide => self.show(Panel::Guide),
                    D::Settings => self.show(Panel::Settings),
                    D::Wallpaper => self.show(Panel::Editor),
                    D::Control => self.show(Panel::Control),
                    D::Close => self.close(),
                    D::Search | D::Add => {
                        Task::batch([self.show(Panel::Search), self.dock.update(m).map(M::Dock)])
                    }
                    D::Up | D::Down if shown != Some(Panel::Search) => Task::none(),
                    _ => self.dock.update(m).map(M::Dock),
                };
            }
            M::Control(m) => {
                use control::Msg as C;
                return match m {
                    C::Settings => self.show(Panel::Settings),
                    C::Wallpaper => self.show(Panel::Editor),
                    C::Close => self.close(),
                    C::Capture => {
                        self.capture = true;
                        Task::batch([self.close(), self.dim(), later(200, M::Shot)])
                    }
                    _ => Task::batch([self.control.update(m).map(M::Control), self.dim()]),
                };
            }
            M::Shot => {
                ipc::spawn("niri", &["msg", "action", "screenshot"]);
                return later(1500, M::Restore);
            }
            M::Restore => {
                self.capture = false;
                return self.dim();
            }
            _ => {}
        }
        Task::none()
    }
    fn reflow(&self) -> Task<Message> {
        let mut tasks = vec![self.resize_dock()];
        for (&id, &panel) in &self.panels {
            if matches!(panel, Panel::Wallpaper | Panel::Dock) {
                continue;
            }
            let layout = self.layout(panel);
            if let Some(size) = layout.size {
                tasks.push(Task::done(Message::SizeChange { id, size }));
            }
            if let Some(margin) = layout.margin {
                tasks.push(Task::done(Message::MarginChange { id, margin }));
            }
            if panel == Panel::Bar {
                tasks.push(Task::done(Message::ExclusiveZoneChange {
                    id,
                    zone_size: layout.exclusive_zone.unwrap(),
                }));
            }
        }
        Task::batch(tasks)
    }
    fn resize_dock(&self) -> Task<Message> {
        let size = self.dock_size();
        let Some((&id, _)) = self.panels.iter().find(|(_, p)| **p == Panel::Dock) else {
            return Task::none();
        };
        Task::batch([
            Task::done(Message::SizeChange { id, size }),
            Task::done(Message::ExclusiveZoneChange {
                id,
                zone_size: size.1 as i32 + 2,
            }),
        ])
    }
    fn bar(&self) -> Element<'_, Message> {
        let mut left = row![].spacing(4).align_y(Alignment::Center);
        for w in &self.spaces {
            let mut ws = row![text(w.idx.to_string()).size(14)]
                .spacing(5)
                .align_y(Alignment::Center);
            let max = if self.size.0 < 800 {
                1
            } else if self.size.0 < 1100 {
                2
            } else {
                7
            };
            for a in w.apps.iter().take(max) {
                ws = match self.icons.get(a).and_then(Option::as_ref) {
                    Some(p) if p.extension().is_some_and(|s| s == "svg") => ws.push(
                        iced::widget::svg(iced::widget::svg::Handle::from_path(p))
                            .width(17)
                            .height(17),
                    ),
                    Some(p) => ws.push(iced::widget::image(p.clone()).width(17).height(17)),
                    None => ws.push(
                        text(a.chars().next().unwrap_or('·').to_uppercase().to_string()).size(13),
                    ),
                }
            }
            if w.apps.len() > max {
                ws = ws.push(text(format!("+{}", w.apps.len() - max)).size(12))
            }
            left = left.push(
                button(ws)
                    .style(if w.focused {
                        button::primary
                    } else {
                        button::text
                    })
                    .padding([4, 9])
                    .on_press(Message::Focus(w.id)),
            );
        }
        let d = chrono::Local::now();
        use chrono::Datelike;
        let day =
            ["월", "화", "수", "목", "금", "토", "일"][d.weekday().num_days_from_monday() as usize];
        let mut s = format!(
            "{}월 {}일 {}   {}",
            d.month(),
            d.day(),
            day,
            d.format("%H:%M")
        );
        if self.size.0 < 780 {
            s = d.format("%H:%M").to_string()
        }
        if self.cal.unread() > 0 {
            s.push_str(&format!("   ● {}", self.cal.unread()))
        }
        let clock = button(text(s).size(14))
            .style(button::text)
            .on_press(Message::Show(Panel::Calendar));
        let icon = |s: &str| {
            text(s.to_string())
                .font(Font::with_name("FiraCode Nerd Font Propo"))
                .size(16)
        };
        let mut right = row![].spacing(3).align_y(Alignment::Center);
        if self.size.0 >= 780 {
            right = right.push(self.tray.view().map(Message::Tray))
        }
        if self.size.0 > 900 {
            right = right.push(
                button(icon("󰊓"))
                    .on_press(Message::Fullscreen)
                    .style(button::text),
            )
        }
        right = right
            .push(
                button(icon(&format!("{}  󰒓", self.control.status())))
                    .on_press(Message::Show(Panel::Control))
                    .style(button::text),
            )
            .push(
                button(icon("󰐥"))
                    .style(button::text)
                    .on_press(Message::Show(Panel::Power)),
            );
        frame(
            stack![
                row![left, space::horizontal(), right]
                    .height(Fill)
                    .align_y(Alignment::Center),
                container(clock).center(Fill)
            ],
            4,
        )
    }
    fn view(&self, id: Id) -> Element<'_, Message> {
        match self.panels.get(&id).copied() {
            Some(Panel::Bar) => self.bar(),
            Some(Panel::Wallpaper) => self.style.background(),
            Some(Panel::Dock) => self.dock.view(self.scale).map(Message::Dock),
            Some(Panel::Settings) if self.settings.is_some() => frame(
                self.settings
                    .as_ref()
                    .unwrap()
                    .view()
                    .map(Message::Settings),
                14,
            ),
            Some(Panel::Guide) => frame(
                guide::view(
                    self.hover,
                    (self.since.elapsed().as_secs_f32().min(2.79) % 1.4) / 1.4,
                ),
                18,
            ),
            Some(Panel::Control) => frame(self.control.view().map(Message::Control), 12),
            Some(Panel::Search) => frame(self.dock.search_view().map(Message::Dock), 14),
            Some(Panel::Tray) => frame(self.tray.menu().map(Message::Tray), 10),
            Some(Panel::Calendar) => frame(self.cal.view(), 18),
            Some(Panel::Editor) => frame(self.style.editor(), 18),
            Some(Panel::Power) => {
                let mut buttons = column![
                    row![
                        text("전원").size(18),
                        space::horizontal(),
                        button("×").style(button::text).on_press(Message::Close)
                    ],
                    button("화면 잠금")
                        .width(Fill)
                        .style(button::secondary)
                        .on_press(Message::Lock)
                ]
                .spacing(6);
                for (cmd, name) in [
                    ("suspend", "절전"),
                    ("logout", "로그아웃"),
                    ("reboot", "다시 시작"),
                    ("poweroff", "전원 끄기"),
                ] {
                    buttons = buttons.push(
                        button(name)
                            .style(button::secondary)
                            .width(Fill)
                            .on_press(Message::Power(cmd)),
                    )
                }
                frame(buttons, 12)
            }
            _ => space().into(),
        }
    }
}
fn main() -> anyhow::Result<()> {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "run".into());
    if arg == "--install" || arg == "--dry-run" {
        return install::install(arg == "--dry-run");
    }
    if arg == "--help" {
        println!(
            "niri-desktop [--install|--dry-run|run|settings|search|control|calendar|guide|wallpaper|close|quit]"
        );
        return Ok(());
    }
    let path = ipc::socket()?;
    let client = UnixDatagram::unbound()?;
    if arg != "run" {
        client.send_to(arg.as_bytes(), path)?;
        return Ok(());
    }
    let lock = std::fs::File::create(path.with_extension("lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    if path.exists() {
        std::fs::remove_file(&path)?
    }
    let result = daemon(
        Desktop::new,
        || "niri-desktop".into(),
        Desktop::update,
        Desktop::view,
    )
    .scale_factor(|d: &Desktop, id| {
        d.panels
            .get(&id)
            .map(|p| ui_scale(d.size, *p))
            .unwrap_or(1.)
    })
    .subscription(Desktop::subscription)
    .theme(|d: &Desktop, _| d.style.theme.clone())
    .style(|_, theme| iced::theme::Style {
        background_color: theme.palette().background,
        text_color: theme.palette().text,
    })
    .settings(Settings {
        default_font: Font::with_name("Noto Sans CJK KR"),
        default_text_size: 15.into(),
        antialiasing: true,
        layer_settings: LayerShellSettings {
            start_mode: StartMode::Background,
            ..Default::default()
        },
        ..Default::default()
    })
    .run();
    let _ = std::fs::remove_file(path);
    result.map_err(|e| anyhow::anyhow!("{e}"))
}
