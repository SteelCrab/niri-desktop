mod appearance;
mod backlight;
mod browser;
mod calendar;
mod capture;
mod control;
mod dimmer;
mod dock;
mod ground;
mod guide;
mod install;
mod ipc;
mod lock;
mod network;
mod remote;
mod rest;
mod settings;
mod system;
mod tray;
mod ui;
mod wire;

use iced::{
    Alignment::Center,
    Element, Fill, Subscription, Task,
    keyboard::{self, Key, key::Named},
    widget::{button, column, container, mouse_area, row, space, text, toggler, tooltip},
    window::Id,
};
use iced_layershell::{
    daemon,
    reexport::{
        Anchor, KeyboardInteractivity as Keyboard, Layer, NewLayerShellSettings, OutputOption,
    },
    settings::{LayerShellSettings, Settings, StartMode},
    to_layer_message,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::net::UnixDatagram,
    sync::Mutex,
    time::{Duration, Instant},
};
use ui::g;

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
    Capture,
    Hint,
    /// A thin strip on the top edge, and the button it drops, while a window fills the monitor.
    Edge,
    Leave,
}
impl Panel {
    /// Opened from the bar or a shortcut and gone as soon as something else is clicked.
    fn popover(self) -> bool {
        matches!(
            self,
            Panel::Control | Panel::Calendar | Panel::Power | Panel::Tray | Panel::Capture
        )
    }
    /// Surfaces that are exactly as tall as what they show.
    fn fitted(self) -> bool {
        self.popover() || matches!(self, Panel::Hint | Panel::Leave)
    }
    /// The size of what opens in the middle of the screen and stays until it is closed.
    fn window(self) -> Option<(f32, f32)> {
        Some(match self {
            Panel::Settings => (740., 620.),
            Panel::Guide => (860., 580.),
            Panel::Editor => (760., 660.),
            _ => return None,
        })
    }
    fn permanent(self) -> bool {
        matches!(self, Panel::Bar | Panel::Dock | Panel::Wallpaper)
    }
}

#[to_layer_message(multi)]
#[derive(Debug, Clone)]
enum Message {
    Idle,
    Start,
    Close,
    /// Ends a question first, then closes.
    Escape,
    Show(Panel),
    Command(String),
    Tick,
    Frame,
    Hover(usize),
    /// A key no widget wanted, with the state of Shift.
    Key(Named, bool),
    SettingsTick,
    Spaces(Vec<ipc::Space>),
    Outputs(Vec<ipc::Output>),
    Reload,
    Light(bool),
    Style(appearance::Msg),
    Cal(calendar::Msg),
    Tray(tray::Msg),
    Dock(dock::Msg),
    Settings(settings::Msg),
    Control(control::Msg),
    Capture(capture::Msg),
    /// Explain the thing under the pointer in the bar or dock.
    /// Its name, then the words, or none when the pointer leaves it. When the pointer moves
    /// to the left, the next thing is entered before this one is left.
    Hint(String, Option<String>),
    ShowHint(u64),
    Focus(u64),
    Full(Option<ipc::Full>),
    /// The pointer reached or left the top edge.
    Edge(bool),
    LeaveButton(u64, bool),
    LeaveFull,
    Stats,
    Lock,
    Rest(rest::Msg),
    Restore,
    Power(rest::Power),
    Logout,
    Focused(Id),
    Unfocused,
    Gone(Id),
    /// A program opened a window and niri gave it the keyboard.
    NewWindow,
    /// Search lost the keyboard a moment ago.
    SearchLeft(Instant),
    /// A click on the wallpaper, and whether it was the right button.
    Ground(bool),
    Resize(Id),
}

/// Where the pointer is. Kept outside the messages: a message per motion would redraw everything.
static POINTER: Mutex<Option<(Id, f32)>> = Mutex::new(None);

type Shape = (
    Option<(u32, u32)>,
    Option<(i32, i32, i32, i32)>,
    Option<i32>,
    Layer,
);
fn shape(l: &NewLayerShellSettings) -> Shape {
    (l.size, l.margin, l.exclusive_zone, l.layer)
}
/// How the load of the computer is shown in the bar.
#[derive(Clone, Copy, PartialEq)]
enum Gauge {
    Values,
    Icon,
    Gone,
}
struct Place {
    panel: Panel,
    output: String,
    shape: Shape,
}
struct Desktop {
    panels: HashMap<Id, Place>,
    current: Option<(Id, Panel)>,
    opened: Instant,
    /// When a program last opened a window that took the keyboard.
    new_window: Option<Instant>,
    /// The full-screen window that has already shown its way out.
    guided: Option<u64>,
    /// A popover that closed because the pointer went elsewhere; its own button must not reopen it.
    left: Option<(Panel, Instant)>,
    spaces: Vec<ipc::Space>,
    outputs: Vec<ipc::Output>,
    scale: f32,
    /// The dock's scale when a window opened. A window that followed the slider would
    /// move away under the pointer.
    dock_then: f32,
    gaps: i32,
    show_battery_percentage: bool,
    style: appearance::Style,
    settings: Option<settings::Settings>,
    control: control::Control,
    capture: capture::Capture,
    dock: dock::Dock,
    cal: calendar::Calendar,
    tray: tray::Tray,
    hover: usize,
    since: Instant,
    /// The keyboard scrolled the guide; rows passing under a still pointer are not hovers.
    keyed: Instant,
    /// The settings tab to come back to when the guide or the editor closes.
    back: Option<usize>,
    icons: HashMap<String, Option<std::path::PathBuf>>,
    /// When the installed apps were last read because of a missing icon.
    looked: Instant,
    capturing: bool,
    dimmer: dimmer::Dimmer,
    rest: rest::Rest,
    load: Option<system::Load>,
    hint: (u64, String),
    hint_of: String,
    hint_at: f32,
    full: Option<ipc::Full>,
    edge: u64,
    /// The bar or the dock.
    hint_from: Panel,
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
        Panel::Bar | Panel::Hint | Panel::Edge | Panel::Leave => (740., 1.),
        Panel::Calendar => (400., 520.),
        Panel::Control => (390., 480.),
        Panel::Guide => (790., 598.),
        Panel::Search => (680., 610.),
        Panel::Capture => (620., 200.),
        Panel::Power | Panel::Tray => (340., 320.),
        Panel::Editor => (780., 690.),
        _ => (764., 644.),
    };
    (width as f32 / min_w)
        .min(height as f32 / min_h)
        .clamp(0.68, preferred)
}
fn scale(settings: &Value) -> f32 {
    settings["dock_scale"]
        .as_f64()
        .unwrap_or(100.)
        .clamp(70., 160.) as f32
        / 100.
}
/// How wide the dock may get.
fn dock_room(screen: (u32, u32)) -> f32 {
    screen.0.saturating_sub(28) as f32
}
/// The bar lines up with the windows below it.
fn gaps(settings: &Value) -> i32 {
    settings["gaps"].as_i64().unwrap_or(16).clamp(4, 48) as i32
}
const BAR: f32 = 40.;
const TOP: i32 = 7;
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
        let mut outputs = ipc::outputs_from(
            &serde_json::from_str::<Value>(&ipc::run("niri", &["msg", "--json", "outputs"]))
                .unwrap_or_default(),
        );
        if outputs.is_empty() {
            outputs.push(ipc::Output {
                name: String::new(),
                size: (1280, 800),
                scale: 1.,
            })
        }
        let saved = ipc::read("settings.json");
        let mut dock = dock::Dock::new();
        dock.show_guests(saved["dock_running"] != false);
        (
            Self {
                panels: Default::default(),
                current: None,
                left: None,
                spaces: vec![],
                outputs,
                scale: scale(&saved),
                dock_then: scale(&saved),
                gaps: gaps(&saved),
                show_battery_percentage: saved["battery_percentage"] == true,
                style: appearance::Style::new(),
                settings: None,
                control: control::Control::new(),
                capture: capture::Capture::new(),
                dock,
                cal: calendar::Calendar::new(),
                tray: tray::Tray::new(),
                hover: 2,
                since: Instant::now(),
                keyed: Instant::now(),
                back: None,
                icons: HashMap::new(),
                looked: Instant::now(),
                capturing: false,
                dimmer: dimmer::Dimmer::new(),
                rest: rest::Rest::new(settings::remote_session()),
                load: None,
                hint: (0, String::new()),
                hint_of: String::new(),
                opened: Instant::now(),
                new_window: None,
                guided: None,
                hint_at: 0.,
                full: None,
                edge: 0,
                hint_from: Panel::Bar,
            },
            Task::done(Message::Start),
        )
    }
    // ---- monitors -----------------------------------------------------------
    fn size(&self, output: &str) -> (u32, u32) {
        self.outputs
            .iter()
            .find(|o| o.name == output)
            .or(self.outputs.first())
            .map_or((1280, 800), |o| o.size)
    }
    fn pixels(&self, output: &str) -> (u32, u32) {
        let (w, h) = self.size(output);
        let scale = self
            .outputs
            .iter()
            .find(|o| o.name == output)
            .map_or(1., |o| o.scale);
        (
            (f64::from(w) * scale).round() as u32,
            (f64::from(h) * scale).round() as u32,
        )
    }
    fn focused_output(&self) -> String {
        self.spaces
            .iter()
            .find(|w| w.focused)
            .map(|w| &w.output)
            .filter(|name| self.outputs.iter().any(|o| o.name == **name))
            .or(self.outputs.first().map(|o| &o.name))
            .cloned()
            .unwrap_or_default()
    }
    /// The monitor whose bar or dock was clicked, or the focused one.
    fn clicked_output(&self) -> String {
        POINTER
            .lock()
            .unwrap()
            .and_then(|(id, _)| self.panels.get(&id))
            .filter(|p| p.panel.permanent())
            .map(|p| p.output.clone())
            .unwrap_or_else(|| self.focused_output())
    }
    /// What the wallpaper editor's preview imitates.
    fn screen(&self, output: &str) -> appearance::Screen {
        let size = self.size(output);
        let (w, h) = (size.0 as f32, size.1 as f32);
        let (dock_w, dock_h) = self.dock_size(size);
        let (dock_w, dock_h) = (dock_w as f32, dock_h as f32);
        let side = self.gaps as f32;
        let bar = BAR * ui_scale(size, Panel::Bar);
        appearance::Screen {
            size,
            density: self.pixels(output).0 as f32 / w * self.zoom(size, Panel::Editor),
            bars: [
                [side, TOP as f32, w - side * 2., bar],
                [(w - dock_w) / 2., h - dock_h - 8., dock_w, dock_h],
            ],
        }
    }
    /// An app that was installed after the shell started is not in the list read then.
    fn find_icons(&mut self) -> Task<Message> {
        let (mut missing, mut new) = (false, false);
        for app in self.spaces.iter().flat_map(|w| &w.apps) {
            let known = self.icons.get(app);
            if app.is_empty() || known.is_some_and(Option::is_some) {
                continue;
            }
            let icon = dock::icon_for(app);
            missing |= icon.is_none();
            // The theme has pictures of apps that were not installed yet.
            new |= (icon.is_none() || !self.dock.knows(app)) && known.is_none();
            self.icons.insert(app.clone(), icon);
        }
        // Some programs have no icon at all. They are not worth reading every file each time.
        if !new && !(missing && self.looked.elapsed() > Duration::from_secs(20)) {
            return Task::none();
        }
        self.looked = Instant::now();
        self.dock.load().map(Message::Dock)
    }
    fn render_wallpapers(&mut self) -> Task<Message> {
        if let Some((id, Panel::Editor)) = self.current
            && let Some(place) = self.panels.get(&id)
        {
            self.style.screen = self.screen(&place.output);
        }
        let mut sizes: Vec<_> = self.outputs.iter().map(|o| self.pixels(&o.name)).collect();
        sizes.sort_unstable();
        sizes.dedup();
        self.style.render(&sizes)
    }
    /// Give each monitor its wallpaper, bar and dock, and forget monitors that went away.
    fn sync_outputs(&mut self) -> Task<Message> {
        let mut tasks = vec![];
        let gone: Vec<_> = self
            .panels
            .iter()
            .filter(|(_, p)| !self.outputs.iter().any(|o| o.name == p.output))
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            tasks.push(self.lose(id));
            tasks.push(Task::done(Message::RemoveWindow(id)));
        }
        let names: Vec<_> = self.outputs.iter().map(|o| o.name.clone()).collect();
        for name in names {
            for panel in [Panel::Wallpaper, Panel::Bar, Panel::Dock] {
                if !self
                    .panels
                    .values()
                    .any(|p| p.panel == panel && p.output == name)
                {
                    tasks.push(self.surface(panel, name.clone()).1)
                }
            }
        }
        tasks.push(self.render_wallpapers());
        Task::batch(tasks)
    }
    /// A surface went away with its monitor. A question about that monitor moves to another one.
    fn lose(&mut self, id: Id) -> Task<Message> {
        let Some(place) = self.panels.remove(&id) else {
            return Task::none();
        };
        if place.panel == Panel::Dock {
            return self.dock.update(dock::Msg::Cancel).map(Message::Dock);
        }
        if self.current.is_none_or(|c| c.0 != id) {
            return Task::none();
        }
        self.current = None;
        let other = self.outputs.iter().find(|o| o.name != place.output);
        if let (true, Some(other)) = (
            self.settings
                .as_ref()
                .is_some_and(settings::Settings::asking),
            other,
        ) {
            let (id, open) = self.surface(Panel::Settings, other.name.clone());
            self.current = Some((id, Panel::Settings));
            return open;
        }
        self.put_away(place.panel);
        Task::none()
    }
    // ---- surfaces -----------------------------------------------------------
    fn dock_size(&self, screen: (u32, u32)) -> (u32, u32) {
        let wide = self.dock.width(self.scale, dock_room(screen));
        (
            wide.ceil().max(120.) as u32,
            (ui::DOCK * self.scale).round() as u32,
        )
    }
    /// What the bar and the dock take from the top and the bottom, each with a gap.
    fn taken(&self, screen: (u32, u32)) -> (i32, i32) {
        let bar = (BAR * ui_scale(screen, Panel::Bar)).ceil() as i32;
        let dock = (ui::DOCK * self.dock_then).round() as i32;
        (TOP + bar + 8, dock + 16)
    }
    /// On a low screen windows shrink until they fit between the bar and the dock.
    fn zoom(&self, screen: (u32, u32), panel: Panel) -> f32 {
        let z = ui_scale(screen, panel);
        let Some((_, tall)) = panel.window() else {
            return z;
        };
        let (top, bottom) = self.taken(screen);
        let free = (screen.1 as i32 - top - bottom) as f32;
        // Smaller letters would be hard to read.
        z.min((free / tall).max(0.76))
    }
    fn layout(&self, panel: Panel, output: &str) -> NewLayerShellSettings {
        let all = Anchor::Top | Anchor::Bottom | Anchor::Right | Anchor::Left;
        let screen = self.size(output);
        let z = self.zoom(screen, panel);
        let bar = (BAR * ui_scale(screen, Panel::Bar)).ceil() as i32;
        let mut s = NewLayerShellSettings {
            anchor: Anchor::empty(),
            layer: Layer::Overlay,
            keyboard_interactivity: Keyboard::OnDemand,
            exclusive_zone: Some(-1),
            namespace: Some(format!("niri-desktop-{panel:?}").to_lowercase()),
            output_option: if output.is_empty() {
                OutputOption::Active
            } else {
                OutputOption::OutputName(output.to_owned())
            },
            ..Default::default()
        };
        // Popovers hang from the bar, one gap below it.
        let below = TOP + bar + 8;
        let (w, h): (f32, f32) = match panel {
            Panel::Wallpaper => {
                s.anchor = all;
                s.layer = Layer::Background;
                s.keyboard_interactivity = Keyboard::None;
                s.size = Some((0, 0));
                return s;
            }
            Panel::Bar => {
                s.anchor = Anchor::Top | Anchor::Left | Anchor::Right;
                s.layer = Layer::Top;
                s.keyboard_interactivity = Keyboard::None;
                s.margin = Some((TOP, self.gaps, 0, self.gaps));
                s.exclusive_zone = Some(bar);
                s.size = Some((0, bar as u32));
                return s;
            }
            Panel::Dock => {
                let size = self.dock_size(screen);
                s.anchor = Anchor::Bottom;
                s.layer = Layer::Top;
                s.keyboard_interactivity = Keyboard::None;
                s.margin = Some((0, 0, 8, 0));
                s.exclusive_zone = Some(size.1 as i32);
                s.size = Some(size);
                return s;
            }
            Panel::Hint => {
                s.anchor = Anchor::Top | Anchor::Left;
                s.keyboard_interactivity = Keyboard::None;
                s.events_transparent = true;
                (0., 0.)
            }
            Panel::Edge => {
                s.anchor = Anchor::Top;
                s.keyboard_interactivity = Keyboard::None;
                s.size = Some((240.min(screen.0 / 2), 4));
                return s;
            }
            Panel::Leave => {
                s.anchor = Anchor::Top;
                s.keyboard_interactivity = Keyboard::None;
                s.margin = Some((10, 0, 0, 0));
                (128., 0.)
            }
            Panel::Tray | Panel::Control | Panel::Power => {
                s.anchor = Anchor::Top | Anchor::Right;
                let right = match panel {
                    Panel::Tray => self.tray.margin(screen.0, 264. * z, self.gaps),
                    _ => self.gaps,
                };
                s.margin = Some((below, right, 0, 0));
                match panel {
                    Panel::Control => (356., 0.),
                    Panel::Power => (204., 0.),
                    _ => (264., 0.),
                }
            }
            Panel::Calendar => {
                s.anchor = Anchor::Top;
                s.margin = Some((below, 0, 0, 0));
                (360., 0.)
            }
            Panel::Capture => {
                s.anchor = Anchor::Bottom;
                s.margin = Some((0, 0, self.dock_size(screen).1 as i32 + 20, 0));
                (0., 0.)
            }
            Panel::Settings | Panel::Guide | Panel::Editor => {
                // File and colour dialogs are normal windows and would open behind the editor.
                if panel == Panel::Editor && self.style.aside() {
                    s.layer = Layer::Bottom;
                }
                panel.window().unwrap_or_default()
            }
            Panel::Search => {
                s.anchor = Anchor::Bottom;
                // Search closes with its focus. The chooser stays while the dock is clicked.
                if self.dock.editing() {
                    s.keyboard_interactivity = Keyboard::Exclusive;
                }
                s.margin = Some((0, 0, self.dock_size(screen).1 as i32 + 16, 0));
                (660., 500.)
            }
        };
        let spare = match panel {
            Panel::Search | Panel::Capture => self.dock_size(screen).1 + 27,
            // Its notifications scroll, so it can end above the dock.
            Panel::Calendar => (below + self.taken(screen).1) as u32,
            _ if panel.popover() => below as u32 + 12,
            _ => 20,
        };
        let limit = (
            screen.0.saturating_sub(24).max(140),
            screen.1.saturating_sub(spare).max(90),
        );
        let (w, h) = if panel == Panel::Capture {
            let size = ui::natural(self.content(panel), limit.0 as f32 / z);
            (size.width.ceil() * z, size.height.ceil() * z)
        } else if panel == Panel::Hint {
            let size = ui::natural(self.content(panel), 420.);
            let bar_z = ui_scale(screen, Panel::Bar);
            let (w, h) = (size.width.ceil() * z, size.height.ceil() * z);
            let most = (screen.0 as f32 - w - 8.).max(8.);
            let left = |middle: f32| (middle - w / 2.).clamp(8., most) as i32;
            if self.hint_from == Panel::Dock {
                let dock = self.dock_size(screen);
                let middle = (screen.0 as f32 - dock.0 as f32) / 2. + self.hint_at;
                s.anchor = Anchor::Bottom | Anchor::Left;
                s.margin = Some((0, 0, dock.1 as i32 + 13, left(middle)));
            } else {
                let middle = self.gaps as f32 + self.hint_at * bar_z;
                s.margin = Some((TOP + bar + 5, 0, 0, left(middle)));
            }
            (w, h)
        } else if panel.fitted() {
            let width = (w * z).min(limit.0 as f32);
            let tall = ui::measure(self.content(panel), width / z, limit.1 as f32 / z);
            (width, tall.ceil() * z)
        } else {
            (w * z, h * z)
        };
        let (w, h) = (
            (w.ceil() as u32).clamp(1, limit.0),
            (h.ceil() as u32).clamp(1, limit.1),
        );
        s.size = Some((w, h));
        if panel.window().is_some() {
            // In the middle of the screen, or as near to it as the bar and the dock allow.
            let (top, bottom) = self.taken(screen);
            let left = screen.1 as i32 - h as i32;
            let y = (left / 2).min(left - bottom).max(top).min(left - 10);
            s.anchor = Anchor::Top;
            s.margin = Some((y.max(0), 0, 0, 0));
        }
        s
    }
    fn surface(&mut self, panel: Panel, output: String) -> (Id, Task<Message>) {
        let layout = self.layout(panel, &output);
        let shape = shape(&layout);
        let (id, t) = Message::layershell_open(layout);
        self.panels.insert(
            id,
            Place {
                panel,
                output,
                shape,
            },
        );
        (id, t)
    }
    /// Surfaces follow their content and their monitor.
    fn fit(&mut self) -> Task<Message> {
        let mut tasks = vec![];
        let wanted: Vec<_> = self
            .panels
            .iter()
            .filter(|(_, p)| !matches!(p.panel, Panel::Wallpaper))
            .map(|(id, p)| (*id, shape(&self.layout(p.panel, &p.output))))
            .collect();
        for (id, shape) in wanted {
            let Some(place) = self.panels.get_mut(&id) else {
                continue;
            };
            let old = std::mem::replace(&mut place.shape, shape);
            if let (true, Some(size)) = (old.0 != shape.0, shape.0) {
                tasks.push(Task::done(Message::SizeChange { id, size }));
            }
            if let (true, Some(margin)) = (old.1 != shape.1, shape.1) {
                tasks.push(Task::done(Message::MarginChange { id, margin }));
            }
            if let (true, Some(zone_size)) = (old.2 != shape.2, shape.2) {
                tasks.push(Task::done(Message::ExclusiveZoneChange { id, zone_size }));
            }
            if old.3 != shape.3 {
                let layer = shape.3;
                tasks.push(Task::done(Message::LayerChange { id, layer }));
            }
        }
        Task::batch(tasks)
    }
    /// End what a panel was doing, such as a search for networks or a typed password.
    fn put_away(&mut self, panel: Panel) {
        match panel {
            Panel::Settings => {
                self.control.watch_brightness(false);
                self.settings = None;
            }
            Panel::Tray => {
                let _ = self.tray.update(tray::Msg::Close);
            }
            Panel::Control => self.control.collapse(),
            Panel::Capture => self.capture.cancel(),
            Panel::Editor => self.style.close(),
            Panel::Search => self.dock.closed(),
            Panel::Power => self.rest.question = None,
            _ => {}
        }
    }
    fn close(&mut self) -> Task<Message> {
        let Some((id, old)) = self.current.take() else {
            return Task::none();
        };
        self.put_away(old);
        self.panels.remove(&id);
        Task::done(Message::RemoveWindow(id))
    }
    fn hide_hint(&mut self) -> Task<Message> {
        self.hint.0 += 1;
        self.remove(|p| p == Panel::Hint)
    }
    fn remove(&mut self, which: impl Fn(Panel) -> bool) -> Task<Message> {
        let ids: Vec<_> = self
            .panels
            .iter()
            .filter(|(_, p)| which(p.panel))
            .map(|(id, _)| *id)
            .collect();
        Task::batch(ids.into_iter().map(|id| {
            self.panels.remove(&id);
            Task::done(Message::RemoveWindow(id))
        }))
    }
    fn show(&mut self, panel: Panel, output: String) -> Task<Message> {
        let hint = self.hide_hint();
        self.dock_then = self.scale;
        let prev = self.current.map(|v| v.1);
        self.back = None;
        let close = self.close();
        let just_left = self
            .left
            .take()
            .is_some_and(|(p, at)| p == panel && at.elapsed() < Duration::from_millis(350));
        if prev == Some(panel) || just_left {
            return Task::batch([hint, close]);
        }
        let prepare = match panel {
            Panel::Settings => {
                let mut settings = settings::Settings::new();
                settings.brightness = self.control.panel_brightness();
                self.settings = Some(settings);
                self.control.watch_brightness(true);
                Task::none()
            }
            Panel::Calendar => {
                self.cal.open();
                Task::none()
            }
            Panel::Guide => {
                self.since = Instant::now();
                Task::none()
            }
            Panel::Capture => self.capture.open().map(Message::Capture),
            Panel::Editor => {
                self.style.screen = self.screen(&output);
                self.style.open()
            }
            Panel::Control => self.control.refresh(true).map(Message::Control),
            _ => Task::none(),
        };
        let (id, open) = self.surface(panel, output);
        self.current = Some((id, panel));
        self.opened = Instant::now();
        Task::batch([hint, close.chain(open).chain(prepare)])
    }
    fn rest(&mut self, msg: rest::Msg) -> Task<Message> {
        let asked = matches!(msg, rest::Msg::Checked(_, Some(_)) | rest::Msg::Failed(..));
        let answered = matches!(msg, rest::Msg::Answer(_));
        if answered && self.rest.unread() {
            return Task::none();
        }
        // The remote server says so only after the shell has started.
        self.rest.remote |= settings::remote_session();
        let docked = self.docked();
        let act = self.rest.update(msg, docked);
        if answered && act == rest::Act::Nothing {
            // Not back to the menu, where 로그아웃 would be under the pointer now.
            return self.close();
        }
        let act = self.act(act);
        // The button may have been pressed elsewhere, or its panel was closed meanwhile.
        if asked && self.current.map(|c| c.1) != Some(Panel::Power) {
            let here = self.focused_output();
            self.left = None;
            let open = self.show(Panel::Power, here);
            return Task::batch([act, open]);
        }
        act
    }
    fn docked(&self) -> bool {
        // Nobody knows yet which monitors there are.
        self.outputs.is_empty()
            || self
                .outputs
                .iter()
                .any(|o| !settings::built_in(&o.name) && o.name != "winit")
    }
    fn act(&mut self, act: rest::Act) -> Task<Message> {
        use rest::{Act, Msg};
        match act {
            Act::Nothing => Task::none(),
            Act::Dark => ipc::action(json!({"PowerOffMonitors":{}})),
            Act::Lock => self.handle(Message::Lock),
            Act::Power(power, force) => {
                let go = Task::perform(rest::go(power, force, true), move |error| {
                    error.map_or(Message::Idle, |words| {
                        Message::Rest(Msg::Failed(power, words))
                    })
                });
                self.close().chain(go)
            }
            // By itself it never insists.
            Act::Check => Task::perform(rest::nap(self.rest.remote, true), |_| Message::Idle),
            Act::Shut(lock) => Task::perform(rest::nap(self.rest.remote, false), move |stays| {
                if stays && lock {
                    Message::Lock
                } else {
                    Message::Idle
                }
            }),
        }
    }
    /// The user turned to something else, which closes whatever does not stay open.
    fn leave(&mut self) -> Task<Message> {
        if let Some((_, panel)) = self.current
            && (panel.popover() || panel == Panel::Search && !self.dock.editing())
            && !self.capture.counting()
            && !self.control.busy_with_input()
        {
            self.left = Some((panel, Instant::now()));
            return self.close();
        }
        Task::none()
    }
    /// Names would only cover a popover or the search results.
    fn quiet(&self) -> bool {
        self.current.is_some_and(|(_, panel)| {
            panel.popover() || panel == Panel::Search && !self.dock.editing()
        })
    }
    /// Opens the control center on a page, turns to it, or closes the page already shown.
    fn control_page(&mut self, page: control::Msg, output: String) -> Task<Message> {
        let before = self.control.page();
        let turn = self.control.update(page).map(Message::Control);
        if self.current.is_some_and(|c| c.1 == Panel::Control) {
            if before == self.control.page() {
                return self.close();
            }
            return turn;
        }
        let open = self.show(Panel::Control, output);
        if self.current.is_none() {
            self.control.collapse();
        }
        Task::batch([turn, open])
    }
    fn dim(&mut self) {
        self.dimmer.set(if self.capturing {
            0.
        } else {
            self.control.dim()
        });
    }
    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            ipc::subscription(),
            Subscription::run(ground::clicks),
            Subscription::run(appearance::elsewhere),
            Subscription::run(rest::events),
            Subscription::run(rest::idle),
            tray::subscription().map(Message::Tray),
            calendar::subscription(),
            self.control.subscription().map(Message::Control),
            dock::subscription().map(Message::Dock),
            iced::time::every(Duration::from_secs(3)).map(|_| Message::Tick),
            iced::event::listen_with(|e, status, id| match e {
                iced::Event::Window(iced::window::Event::Resized(_)) => Some(Message::Resize(id)),
                iced::Event::Window(iced::window::Event::Focused) => Some(Message::Focused(id)),
                iced::Event::Window(iced::window::Event::Unfocused) => Some(Message::Unfocused),
                iced::Event::Window(iced::window::Event::Closed) => Some(Message::Gone(id)),
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    *POINTER.lock().unwrap() = Some((id, position.x));
                    None
                }
                iced::Event::InputMethod(event) => {
                    Some(Message::Dock(dock::Msg::Preedit(match event {
                        iced::advanced::input_method::Event::Preedit(words, _) => words,
                        _ => String::new(),
                    })))
                }
                iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: Key::Named(key),
                    modifiers,
                    ..
                }) => match key {
                    Named::Escape => Some(Message::Escape),
                    Named::ArrowUp => Some(Message::Dock(dock::Msg::Up)),
                    Named::ArrowDown => Some(Message::Dock(dock::Msg::Down)),
                    Named::Tab
                    | Named::ArrowLeft
                    | Named::ArrowRight
                    | Named::Space
                    | Named::Enter
                    | Named::Home
                    | Named::End
                    | Named::PageUp
                    | Named::PageDown
                        if status == iced::event::Status::Ignored =>
                    {
                        Some(Message::Key(key, modifiers.shift()))
                    }
                    _ => None,
                },
                _ => None,
            }),
        ];
        match self.current.map(|v| v.1) {
            Some(Panel::Settings) => subs
                .push(iced::time::every(Duration::from_millis(250)).map(|_| Message::SettingsTick)),
            Some(Panel::Guide) if self.since.elapsed().as_secs_f32() < guide::PLAY + 0.05 => {
                subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::Frame))
            }
            _ => {}
        }
        Subscription::batch(subs)
    }
    fn update(&mut self, msg: Message) -> Task<Message> {
        // An animation frame or a hovered shortcut never changes a surface's size.
        let still = matches!(
            msg,
            Message::Frame | Message::Hover(_) | Message::SettingsTick | Message::Idle
        );
        let task = self.handle(msg);
        if still {
            return task;
        }
        // Our own windows are in the dock while they are open, like those of any other app.
        let own = match self.current.map(|t| t.1) {
            Some(Panel::Settings) => Some("niri-settings"),
            Some(Panel::Editor) => Some("niri-wallpaper"),
            _ => None,
        };
        let apps = self.spaces.iter().flat_map(|w| &w.apps);
        self.dock.follow(apps.map(String::as_str).chain(own));
        // Side by side: joining a network, a dialog or a photo being opened must not hold back
        // a resize. Changes to a surface that does not exist yet wait for it in iced_layershell.
        Task::batch([task, self.fit()])
    }
    fn handle(&mut self, msg: Message) -> Task<Message> {
        use Message as M;
        let shown = self.current.map(|t| t.1);
        match msg {
            M::Start => {
                // Dimming waits for the first reading: a laptop panel has its own backlight.
                self.control.dark = !self.style.light;
                return self.sync_outputs();
            }
            M::Command(cmd) => {
                let here = self.focused_output();
                if let Some(words) = cmd.strip_prefix("theme ") {
                    return self.style.wear(words);
                }
                let panel = match cmd.as_str() {
                    "wallpaper" if shown == Some(Panel::Editor) => return Task::none(),
                    "search" => return self.handle(M::Dock(dock::Msg::Search)),
                    "close" => return self.close(),
                    "quit" => return iced::exit(),
                    "wifi" | "bluetooth" => {
                        let tab = if cmd == "wifi" {
                            control::Msg::Wifi
                        } else {
                            control::Msg::Bluetooth
                        };
                        return self.control_page(tab, here);
                    }
                    "control" => Panel::Control,
                    "settings" if shown == Some(Panel::Settings) => return Task::none(),
                    "settings" => Panel::Settings,
                    "calendar" => Panel::Calendar,
                    "guide" => Panel::Guide,
                    "wallpaper" => Panel::Editor,
                    "capture" => Panel::Capture,
                    "power" => Panel::Power,
                    _ => return Task::none(),
                };
                return self.show(panel, here);
            }
            M::Outputs(found) if found != self.outputs => {
                self.outputs = found;
                if let Some(s) = &mut self.settings {
                    s.update(settings::Msg::Changed)
                }
                // The laptop's own screen may have been switched on or off.
                return Task::batch([
                    self.sync_outputs(),
                    self.control.refresh(false).map(M::Control),
                ]);
            }
            M::Resize(id) if self.panels.get(&id).map(|p| p.panel) == Some(Panel::Wallpaper) => {
                return ipc::outputs();
            }
            M::Gone(id) => {
                // The compositor closed it, for example with its monitor.
                return Task::batch([self.lose(id), ipc::outputs()]);
            }
            M::Focused(clicked) => {
                // layershellev sends the keys to the clicked surface. The chooser stays open
                // while the dock is clicked, so let it take the keyboard once more.
                if let Some((id, Panel::Search)) = self.current
                    && id != clicked
                    && self.dock.editing()
                {
                    let keys = |keyboard_interactivity| M::KeyboardInteractivityChange {
                        id,
                        keyboard_interactivity,
                    };
                    return Task::done(keys(Keyboard::None))
                        .chain(later(40, keys(Keyboard::Exclusive)));
                }
            }
            // Only one surface holds the keyboard, and this event names the last clicked one.
            M::Unfocused => {
                // After a short tap this still tells about the panel that was open before.
                if self.opened.elapsed() < Duration::from_millis(150) {
                    return Task::none();
                }
                if shown == Some(Panel::Search) {
                    // Perhaps nobody clicked elsewhere and an app has just opened its window.
                    return later(120, M::SearchLeft(self.opened));
                }
                return self.leave();
            }
            M::SearchLeft(since) if shown == Some(Panel::Search) && since == self.opened => {
                let late = |at: Instant| at.elapsed() < Duration::from_millis(700);
                if !self.new_window.take().is_some_and(late) || self.dock.editing() {
                    return self.leave();
                }
                // A new surface gets the keyboard back. What was typed is kept.
                let Some((id, _)) = self.current else {
                    return Task::none();
                };
                let Some(place) = self.panels.remove(&id) else {
                    return Task::none();
                };
                let (next, open) = self.surface(Panel::Search, place.output);
                self.current = Some((next, Panel::Search));
                self.opened = Instant::now();
                return Task::done(M::RemoveWindow(id)).chain(open);
            }
            M::NewWindow => self.new_window = Some(Instant::now()),
            M::Ground(true) => return self.handle(M::Command("wallpaper".into())),
            // What closes when a window is clicked closes here too.
            M::Ground(false) => return self.leave(),
            M::Show(p) => {
                let output = self.clicked_output();
                return self.show(p, output);
            }
            M::Escape => {
                // While the editor waits for a dialog, Escape belongs to that dialog.
                let waits = shown == Some(Panel::Control) && self.control.escape()
                    || shown == Some(Panel::Settings)
                        && self
                            .settings
                            .as_mut()
                            .is_some_and(settings::Settings::escape);
                let dialog = shown == Some(Panel::Editor) && self.style.aside();
                if !waits && !dialog {
                    return self.handle(M::Close);
                }
            }
            M::Close => {
                // The guide and the editor give way to the settings they were opened from.
                let back = self
                    .back
                    .take()
                    .filter(|_| matches!(shown, Some(Panel::Guide | Panel::Editor)));
                let output = self.clicked_output();
                let close = self.close();
                let Some(tab) = back else {
                    return close;
                };
                return Task::batch([
                    close.chain(self.show(Panel::Settings, output)),
                    Task::done(M::Settings(settings::Msg::Tab(tab))),
                ]);
            }
            M::Hint(what, None) if what != self.hint_of => {}
            M::Hint(what, words) => {
                self.hint_of = what;
                let hide = self.hide_hint();
                let Some(words) = words.filter(|w| !w.is_empty() && !self.quiet()) else {
                    return hide;
                };
                self.hint.1 = words;
                return Task::batch([hide, later(450, M::ShowHint(self.hint.0))]);
            }
            M::ShowHint(serial) if serial == self.hint.0 && !self.quiet() => {
                let Some((id, x)) = *POINTER.lock().unwrap() else {
                    return Task::none();
                };
                if let Some(place) = self
                    .panels
                    .get(&id)
                    .filter(|p| matches!(p.panel, Panel::Bar | Panel::Dock))
                {
                    let output = place.output.clone();
                    self.hint_from = place.panel;
                    self.hint_at = if self.hint.1 == calendar::PEEK {
                        // The month hangs from the middle of the bar, like the calendar.
                        let bar_z = ui_scale(self.size(&output), Panel::Bar);
                        (self.size(&output).0 as f32 / 2. - self.gaps as f32) / bar_z
                    } else {
                        x
                    };
                    return self.surface(Panel::Hint, output).1;
                }
            }
            M::Reload => {
                let saved = ipc::read("settings.json");
                self.scale = scale(&saved);
                self.gaps = gaps(&saved);
                self.show_battery_percentage = saved["battery_percentage"] == true;
                self.dock.show_guests(saved["dock_running"] != false);
                self.rest.plan(&saved);
                browser::darken(saved["dark_pages"] == true && !self.style.light);
            }
            M::Tick => {
                if self.load.is_some() {
                    self.load = Some(system::Load::read(self.load))
                }
                if let Some(words) = self.rest.charge(system::battery()) {
                    rest::warn(&words);
                }
                // A browser or a web app may have been installed.
                browser::darken(
                    ipc::read("settings.json")["dark_pages"] == true && !self.style.light,
                );
                // The mark goes away while the session ends, which must not look like somebody here.
                self.rest.remote |= settings::remote_session();
                let docked = self.docked();
                let due = match self.rest.shut(docked) {
                    rest::Act::Nothing => self.rest.due(),
                    act => act,
                };
                return Task::batch([ipc::outputs(), self.style.sync(), self.act(due)]);
            }
            M::Full(full) => {
                self.full = full;
                let gone = self.remove(|p| matches!(p, Panel::Edge | Panel::Leave));
                self.edge += 1;
                let Some(full) = self.full.clone() else {
                    return gone;
                };
                let strip = self.surface(Panel::Edge, full.output.clone()).1;
                // Once per window, show where the way out is. Another workspace may have been
                // in front meanwhile.
                if self.guided.replace(full.window) == Some(full.window) {
                    return Task::batch([gone, strip]);
                }
                let button = self.surface(Panel::Leave, full.output).1;
                let serial = self.edge;
                return Task::batch([
                    gone,
                    strip,
                    button,
                    later(3000, M::LeaveButton(serial, false)),
                ]);
            }
            M::Edge(inside) => {
                self.edge += 1;
                return later(
                    if inside { 120 } else { 700 },
                    M::LeaveButton(self.edge, inside),
                );
            }
            M::LeaveButton(serial, show) if serial == self.edge => {
                let shown = self.panels.values().any(|p| p.panel == Panel::Leave);
                match (&self.full, show) {
                    (Some(full), true) if !shown => {
                        let output = full.output.clone();
                        return self.surface(Panel::Leave, output).1;
                    }
                    (_, false) => return self.remove(|p| p == Panel::Leave),
                    _ => {}
                }
            }
            M::LeaveFull => {
                if let Some(full) = &self.full {
                    return ipc::action(json!({"UnsetWindowFullscreen":{"id":full.window}}));
                }
            }
            M::Stats => {
                self.load = match self.load {
                    Some(_) => None,
                    None => Some(system::Load::read(None)),
                };
                if self.load.is_some() {
                    // The first processor reading needs something to compare with.
                    return later(400, M::Tick);
                }
            }
            M::SettingsTick => {
                if let Some(s) = &mut self.settings {
                    s.update(settings::Msg::Tick)
                }
            }
            M::Light(light) => {
                self.style.light = light;
                self.style.recolor(true);
                self.control.dark = !light;
                browser::darken(ipc::read("settings.json")["dark_pages"] == true && !light);
                if let Some(s) = &mut self.settings {
                    s.update(settings::Msg::Changed)
                }
            }
            M::Style(m) => return self.style.update(m),
            M::Focus(id) => return ipc::action(json!({"FocusWorkspace":{"reference":{"Id":id}}})),
            M::Lock => {
                ipc::spawn("/proc/self/exe", &["lock"]);
                return self.close();
            }
            M::Rest(msg) => return self.rest(msg),
            M::Logout => {
                ipc::spawn("niri", &["msg", "action", "quit", "-s"]);
                return self.close();
            }
            M::Power(power) => {
                self.rest.remote |= settings::remote_session();
                let ask = rest::obstacle(power, self.rest.remote, false);
                return Task::perform(ask, move |found| M::Rest(rest::Msg::Checked(power, found)));
            }
            M::Tray(tray::Msg::ShowMenu) => {
                if shown != Some(Panel::Tray) {
                    // The tray itself ignores the click that closed its panel.
                    self.left = None;
                    return self.show(Panel::Tray, self.tray.output().to_owned());
                }
            }
            M::Tray(tray::Msg::Close) if shown == Some(Panel::Tray) => return self.close(),
            M::Tray(tray::Msg::Hint(what, words)) => return self.handle(M::Hint(what, words)),
            M::Tray(m) if m.clicked() => {
                // Its menu opens under this icon once the app has answered.
                let pointer = *POINTER.lock().unwrap();
                if let Some((id, x)) = pointer
                    && let Some(place) = self.panels.get(&id).filter(|p| p.panel == Panel::Bar)
                {
                    let output = place.output.clone();
                    let bar_z = ui_scale(self.size(&output), Panel::Bar);
                    let x = self.gaps as f32 + x * bar_z;
                    self.tray
                        .place(output, (x as i32, TOP + (BAR * bar_z) as i32));
                }
                return self.tray.update(m).map(M::Tray);
            }
            M::Tray(m) => return self.tray.update(m).map(M::Tray),
            M::Cal(m) => {
                let peek = matches!(m, calendar::Msg::Peek);
                let task = self.cal.update(m, shown == Some(Panel::Calendar));
                if peek {
                    return self.handle(M::Hint("clock".into(), Some(calendar::PEEK.into())));
                }
                return task;
            }
            M::Spaces(ws) => {
                self.spaces = ws;
                return self.find_icons();
            }
            M::Hover(i) if self.keyed.elapsed() > Duration::from_millis(250) => {
                self.hover = i;
                self.since = Instant::now()
            }
            M::Key(key, shift) => match shown {
                Some(Panel::Guide) => {
                    if let Some((next, scroll)) = guide::key(self.hover, key, shift) {
                        self.hover = next;
                        self.since = Instant::now();
                        self.keyed = self.since;
                        return scroll;
                    }
                }
                Some(Panel::Settings) => {
                    if let Some(s) = &mut self.settings {
                        return s.key(key, shift).map(M::Settings);
                    }
                }
                Some(Panel::Power) => {
                    if let Some(yes) = self.rest.key(key) {
                        return self.rest(rest::Msg::Answer(yes));
                    }
                }
                Some(Panel::Search) if key == Named::Tab => {
                    return self.handle(M::Dock(dock::Msg::Tab(shift)));
                }
                _ => {}
            },
            M::Settings(m) => match m {
                settings::Msg::Brightness(value) => {
                    if let Some(settings) = &mut self.settings
                        && !settings.asking()
                        && self.control.panel_brightness().is_some()
                    {
                        settings.update(m);
                        return self.handle(M::Control(control::Msg::Brightness(value)));
                    }
                }
                settings::Msg::Network(network::Msg::Wifi) => {
                    let output = self.clicked_output();
                    return self.control_page(control::Msg::Wifi, output);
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
                settings::Msg::Guide | settings::Msg::Wallpaper => {
                    let back = self.settings.as_ref().map(settings::Settings::tab);
                    let task = self.handle(M::Show(match m {
                        settings::Msg::Guide => Panel::Guide,
                        _ => Panel::Editor,
                    }));
                    self.back = back;
                    return task;
                }
                _ => {
                    // The dock follows its slider; the file is written when it rests.
                    if let settings::Msg::Slider("dock_scale", percent) = m {
                        self.scale = percent.clamp(70, 160) as f32 / 100.
                    }
                    if let Some(s) = &mut self.settings {
                        s.update(m)
                    }
                }
            },
            M::Dock(m) => {
                use dock::Msg as D;
                return match m {
                    D::Guide => self.handle(M::Show(Panel::Guide)),
                    D::Settings => self.handle(M::Show(Panel::Settings)),
                    D::Wallpaper => self.handle(M::Show(Panel::Editor)),
                    D::Control => self.handle(M::Show(Panel::Control)),
                    D::Capture => self.handle(M::Show(Panel::Capture)),
                    D::Power => self.handle(M::Show(Panel::Power)),
                    D::Close => self.close(),
                    D::Hint(what, words) => self.handle(M::Hint(what, words)),
                    D::Loaded(_) => {
                        let task = self.dock.update(m).map(M::Dock);
                        // This may not ask for the list again: it was read just now.
                        self.looked = Instant::now();
                        for app in self.spaces.iter().flat_map(|w| &w.apps) {
                            self.icons.insert(app.clone(), dock::icon_for(app));
                        }
                        task
                    }
                    D::Search | D::Add => {
                        let add = matches!(m, D::Add);
                        match self.current {
                            Some((_, Panel::Search)) if !add || self.dock.editing() => {
                                return self.close();
                            }
                            Some((id, Panel::Search)) => {
                                let keyboard_interactivity = Keyboard::Exclusive;
                                return Task::batch([
                                    Task::done(M::KeyboardInteractivityChange {
                                        id,
                                        keyboard_interactivity,
                                    }),
                                    self.dock.update(m).map(M::Dock),
                                ]);
                            }
                            _ => {}
                        }
                        if add {
                            // The click on + took the focus from search, and now wants the chooser.
                            self.left = None;
                        }
                        let output = self.clicked_output();
                        let prepare = self.dock.update(m).map(M::Dock);
                        Task::batch([self.show(Panel::Search, output), prepare])
                    }
                    D::Tab(_) | D::Preedit(_) if shown != Some(Panel::Search) => Task::none(),
                    D::Up if shown != Some(Panel::Search) => {
                        self.handle(M::Key(Named::ArrowUp, false))
                    }
                    D::Down if shown != Some(Panel::Search) => {
                        self.handle(M::Key(Named::ArrowDown, false))
                    }
                    _ => self.dock.update(m).map(M::Dock),
                };
            }
            M::Control(m) => {
                use control::Msg as C;
                return match m {
                    C::Settings => self.handle(M::Show(Panel::Settings)),
                    C::Wallpaper => self.handle(M::Show(Panel::Editor)),
                    C::Capture => self.handle(M::Show(Panel::Capture)),
                    C::Lock => self.handle(M::Lock),
                    C::Close => self.close(),
                    _ => {
                        let turned = matches!(m, C::Wheel(_) | C::Action(control::Action::Mute));
                        if let C::Finished(control::Action::Light(Some(_), _), Err(reason)) = &m
                            && let Some(settings) = &mut self.settings
                        {
                            settings.brightness_failed(reason);
                        }
                        let task = self.control.update(m).map(M::Control);
                        if let Some(settings) = &mut self.settings {
                            settings.brightness = self.control.panel_brightness();
                        }
                        self.dim();
                        if turned {
                            // The pointer is on the button, so the hint is about it.
                            self.hint.1 = self.control.status().words;
                        }
                        task
                    }
                };
            }
            M::Capture(m) => {
                let fired = matches!(m, capture::Msg::Fire(_));
                let (task, next) = self.capture.update(m);
                let task = task.map(M::Capture);
                return match next {
                    capture::Next::Stay if fired => Task::batch([task, later(1500, M::Restore)]),
                    capture::Next::Stay => task,
                    capture::Next::Close => Task::batch([task, self.close()]),
                    capture::Next::Clear(mode) => {
                        self.capturing = true;
                        self.dim();
                        Task::batch([
                            self.close(),
                            later(260, M::Capture(capture::Msg::Fire(mode))),
                        ])
                    }
                };
            }
            M::Restore => {
                self.capturing = false;
                self.dim();
            }
            _ => {}
        }
        Task::none()
    }
    // ---- views --------------------------------------------------------------
    /// The numbers of the workspaces, each with at most this many of its apps.
    fn workspaces(&self, output: &str, most: usize) -> Element<'_, Message> {
        let mut line = row![].spacing(3).align_y(Center);
        for w in self
            .spaces
            .iter()
            .filter(|w| w.output == output || output.is_empty())
        {
            let number = text(w.idx.to_string())
                .size(14)
                .font(ui::MEDIUM)
                .line_height(1.2);
            let mut ws = row![if w.urgent {
                number.style(ui::warn)
            } else if w.active {
                number.style(ui::accent)
            } else {
                number.style(ui::dim)
            }]
            .spacing(6)
            .align_y(Center);
            for a in w.apps.iter().take(most) {
                ws = ws.push(ui::app_icon(
                    self.icons.get(a).and_then(Option::as_ref),
                    a,
                    18.,
                ));
            }
            if most > 0 && w.apps.len() > most {
                ws = ws.push(
                    text(format!("+{}", w.apps.len() - most))
                        .size(12)
                        .style(ui::dim),
                )
            }
            line = line.push(
                button(container(ws).center_y(Fill))
                    .height(30)
                    .padding([0, 10])
                    .style(ui::pick(w.active))
                    .on_press(Message::Focus(w.id)),
            );
        }
        line.into()
    }
    fn clock(&self, wide: bool) -> Element<'_, Message> {
        let now = chrono::Local::now();
        use chrono::Datelike;
        let day = ["월", "화", "수", "목", "금", "토", "일"]
            [now.weekday().num_days_from_monday() as usize];
        let mut clock = row![].spacing(9).align_y(Center);
        if wide {
            clock = clock.push(
                text(format!("{}월 {}일 {day}", now.month(), now.day()))
                    .size(14)
                    .style(ui::dim),
            );
        }
        clock = clock.push(
            text(now.format("%H:%M").to_string())
                .size(14.5)
                .font(ui::MEDIUM)
                .style(ui::strong),
        );
        if self.cal.dnd() {
            clock = clock.push(ui::icon(g::BELL_OFF, 14.).style(ui::dim));
        } else if self.cal.unread() > 0 {
            clock = clock.push(
                row![
                    ui::icon(g::BELL, 14.).style(ui::accent),
                    text(self.cal.unread().to_string())
                        .size(13)
                        .font(ui::MEDIUM)
                        .style(ui::accent)
                ]
                .spacing(3)
                .align_y(Center),
            );
        }
        mouse_area(
            button(container(clock).center_y(Fill))
                .height(30)
                .padding([0, 12])
                .style(ui::ghost)
                .on_press(Message::Show(Panel::Calendar)),
        )
        .on_enter(Message::Cal(calendar::Msg::Peek))
        .on_exit(Message::Hint("clock".into(), None))
        .on_scroll(|delta| Message::Cal(calendar::Msg::Wheel(delta)))
        .on_right_press(Message::Cal(calendar::Msg::Today))
        .into()
    }
    /// The right end of the bar: load, apps in the tray, music, state and power.
    fn tools(&self, load: Gauge, folded: bool) -> Element<'_, Message> {
        fn hint<'a>(
            el: impl Into<Element<'a, Message>>,
            what: &str,
            words: String,
        ) -> Element<'a, Message> {
            mouse_area(el)
                .on_enter(Message::Hint(what.into(), Some(words)))
                .on_exit(Message::Hint(what.into(), None))
                .into()
        }
        let mut right = row![].spacing(2).align_y(Center);
        let small = |glyph: &'static str, message: Message| {
            button(ui::icon(glyph, 16.).width(18).height(Fill))
                .height(30)
                .padding([0, 7])
                .style(ui::ghost)
                .on_press(message)
        };
        if load != Gauge::Gone {
            let words = match &self.load {
                // Without room in the bar the values stand in the hint.
                Some(l) if load == Gauge::Icon => {
                    let cpu = l.cpu.map_or("–".into(), |c| format!("{c}%"));
                    let heat = l.heat.map_or(String::new(), |h| format!("\n온도 {h}°"));
                    format!("CPU {cpu}\n메모리 {:.1} / {:.1} GB{heat}", l.used, l.total)
                }
                Some(l) => format!("메모리 {:.1} / {:.1} GB", l.used, l.total),
                None => "CPU, 메모리, 온도".into(),
            };
            let mut stats = row![ui::icon("\u{f04c5}", 16.).width(18)]
                .spacing(9)
                .align_y(Center);
            if let Some(l) = self.load.as_ref().filter(|_| load == Gauge::Values) {
                let part = |name: &'static str, value: String, hot: bool| {
                    row![
                        text(name).size(12).style(ui::dim),
                        text(value)
                            .size(13)
                            .style(if hot { ui::warn } else { ui::strong })
                    ]
                    .spacing(4)
                    .align_y(Center)
                };
                stats = stats
                    .push(part(
                        "CPU",
                        l.cpu.map_or("–".into(), |c| format!("{c}%")),
                        l.cpu.is_some_and(|c| c >= 90),
                    ))
                    .push(part("메모리", format!("{}%", l.memory), l.memory >= 90));
                if let Some(heat) = l.heat {
                    stats = stats.push(part("온도", format!("{heat}°"), heat >= 90));
                }
            }
            right = right.push(hint(
                button(container(stats).center_y(Fill))
                    .height(30)
                    .padding([0, 8])
                    .style(ui::ghost)
                    .on_press(Message::Stats),
                "load",
                words,
            ));
        }
        right = right.push(self.tray.view(folded).map(Message::Tray));
        let status = self.control.status();
        if let Some((playing, name, toggle)) = status.media {
            let button = small(
                if playing { g::PAUSE } else { g::PLAY },
                Message::Control(toggle),
            );
            right = right.push(
                mouse_area(button)
                    .on_enter(Message::Hint("media".into(), Some(name)))
                    .on_exit(Message::Hint("media".into(), None))
                    .on_middle_press(Message::Control(control::Msg::Track("Previous")))
                    .on_right_press(Message::Control(control::Msg::Track("Next"))),
            );
        }
        if self.rest.awake {
            right = right.push(hint(
                small("\u{f0176}", Message::Rest(rest::Msg::Awake(false))),
                "awake",
                "깨어 있기 끄기".into(),
            ));
        }
        // One button for the connection, sound and battery. The values are in its hint and panel.
        // Fixed slots, so that the bar stands still when a glyph changes.
        let mut state = row![].spacing(7).align_y(Center);
        for (glyph, level) in status.glyphs {
            state = state.push(ui::icon(glyph, 16.).width(18).style(match level {
                control::Level::Fine => ui::strong,
                control::Level::Off => ui::faint,
                control::Level::Low => ui::warn,
                control::Level::Empty => ui::bad,
            }));
        }
        if self.show_battery_percentage
            && let Some(charge) = status.battery_percentage
        {
            state = state.push(
                text(format!("{charge}%"))
                    .size(13)
                    .font(ui::MEDIUM)
                    .width(38)
                    .style(ui::strong),
            );
        }
        let open = self.current.is_some_and(|c| c.1 == Panel::Control);
        right = right.push(
            mouse_area(
                button(container(state).center_y(Fill))
                    .height(30)
                    .padding([0, 11])
                    .style(ui::pick(open))
                    .on_press(Message::Show(Panel::Control)),
            )
            .on_enter(Message::Hint("state".into(), Some(status.words)))
            .on_exit(Message::Hint("state".into(), None))
            .on_middle_press(Message::Control(control::Msg::Action(
                control::Action::Mute,
            )))
            .on_scroll(|delta| Message::Control(control::Msg::Wheel(delta))),
        );
        right = right.push(hint(
            small(g::POWER, Message::Show(Panel::Power)),
            "power",
            "전원".into(),
        ));
        right.into()
    }
    /// The clock stands in the middle, so each side has half of the rest and shows what fits.
    fn bar(&self, output: &str) -> Element<'_, Message> {
        let screen = self.size(output);
        let wide = screen.0 >= 780;
        let width = |part| ui::natural(part, f32::INFINITY).width;
        let inside = (screen.0 as i32 - 2 * self.gaps) as f32 / ui_scale(screen, Panel::Bar) - 10.;
        let room = (inside - width(self.clock(wide))) / 2. - 6.;
        let most = [7, 5, 4, 3, 2, 1]
            .into_iter()
            .find(|most| width(self.workspaces(output, *most)) <= room)
            .unwrap_or(0);
        let (load, folded) = [
            (Gauge::Values, false),
            (Gauge::Icon, false),
            (Gauge::Icon, true),
        ]
        .into_iter()
        .find(|(load, folded)| width(self.tools(*load, *folded)) <= room)
        .unwrap_or((Gauge::Gone, true));
        let side = |part| container(part).width(Fill).center_y(Fill).clip(true);
        container(
            row![
                side(self.workspaces(output, most)),
                self.clock(wide),
                side(self.tools(load, folded)).align_right(Fill),
            ]
            .height(Fill)
            .align_y(Center),
        )
        .width(Fill)
        .height(Fill)
        .padding(5)
        .style(|t: &iced::Theme| ui::panel_radius(t, 14.))
        .into()
    }
    fn power(&self) -> Element<'_, Message> {
        let item = |glyph, name, message| {
            button(
                row![
                    ui::icon(glyph, 18.).width(20).style(ui::dim),
                    text(name).size(14.5)
                ]
                .spacing(12)
                .align_y(Center),
            )
            .width(Fill)
            .padding([9, 12])
            .style(ui::ghost)
            .on_press(message)
        };
        if let Some(question) = &self.rest.question {
            return power_question(question, self.rest.remote, self.rest.focus);
        }
        let awake = row![
            ui::icon("\u{f0176}", 18.).width(20).style(ui::dim),
            text("깨어 있기").size(14.5).width(Fill),
            toggler(self.rest.awake)
                .size(20)
                .style(ui::switch)
                .on_toggle(|on| Message::Rest(rest::Msg::Awake(on))),
        ]
        .spacing(12)
        .align_y(Center);
        column![
            item(g::LOCK, "잠금", Message::Lock),
            item(g::SLEEP, "절전", Message::Power(rest::Power::Sleep)),
            tooltip(
                container(awake).padding([9, 12]),
                container(text("자동 잠금과 절전을 멈춥니다").size(12.5))
                    .padding([3, 8])
                    .style(ui::hint),
                tooltip::Position::Bottom,
            )
            .delay(Duration::from_millis(450)),
            container(ui::divider()).padding([5, 10]),
            item(g::LOGOUT, "로그아웃", Message::Logout),
            item(
                g::RESTART,
                "다시 시작",
                Message::Power(rest::Power::Restart)
            ),
            item(g::POWER, "전원 끄기", Message::Power(rest::Power::Off)),
        ]
        .into()
    }
    /// A panel's content with its frame. Fitted panels are only as tall as they need to be.
    fn content(&self, panel: Panel) -> Element<'_, Message> {
        let (body, padding): (Element<_>, f32) = match panel {
            Panel::Settings => match &self.settings {
                Some(s) => (s.view().map(Message::Settings), 0.),
                None => (space().into(), 0.),
            },
            Panel::Guide => (
                guide::view(self.hover, self.since.elapsed().as_secs_f32()),
                20.,
            ),
            Panel::Control => (self.control.view().map(Message::Control), 14.),
            Panel::Search => (self.dock.search_view().map(Message::Dock), 12.),
            Panel::Tray => (self.tray.menu().map(Message::Tray), 7.),
            Panel::Calendar => (self.cal.view(), 16.),
            Panel::Editor => (self.style.editor(), 20.),
            Panel::Power => (self.power(), 7.),
            Panel::Capture => {
                return container(self.capture.view().map(Message::Capture))
                    .padding(10)
                    .style(ui::panel)
                    .into();
            }
            Panel::Hint if self.hint.1 == calendar::PEEK => return self.cal.peek(),
            Panel::Hint => {
                return container(text(&self.hint.1).size(12.5))
                    .padding([5, 10])
                    .style(ui::hint)
                    .into();
            }
            Panel::Edge => {
                return mouse_area(space().width(Fill).height(Fill))
                    .on_enter(Message::Edge(true))
                    .on_exit(Message::Edge(false))
                    .into();
            }
            Panel::Leave => {
                let button = button(
                    container(
                        row![
                            ui::icon("\u{f0294}", 17.).style(ui::dim),
                            ui::keycaps("⌘ ⇧ F")
                        ]
                        .spacing(9)
                        .align_y(Center),
                    )
                    .center_x(Fill),
                )
                .width(Fill)
                .padding(7)
                .style(ui::ghost)
                .on_press(Message::LeaveFull);
                return mouse_area(container(button).padding(4).style(ui::panel))
                    .on_enter(Message::Edge(true))
                    .on_exit(Message::Edge(false))
                    .into();
            }
            Panel::Bar | Panel::Dock | Panel::Wallpaper => {
                return space().into();
            }
        };
        let frame = container(body)
            .width(Fill)
            .padding(padding)
            .style(ui::panel);
        if panel.fitted() {
            frame.into()
        } else {
            frame.height(Fill).into()
        }
    }
    fn view(&self, id: Id) -> Element<'_, Message> {
        let Some(place) = self.panels.get(&id) else {
            return space().into();
        };
        match place.panel {
            Panel::Bar => self.bar(&place.output),
            Panel::Wallpaper => self.style.background(self.pixels(&place.output)),
            Panel::Dock => {
                let room = dock_room(self.size(&place.output));
                self.dock.view(self.scale, room).map(Message::Dock)
            }
            panel => self.content(panel),
        }
    }
}
/// Takes the place of the power menu until it is answered.
fn power_question(
    (power, obstacle): &(rest::Power, rest::Obstacle),
    remote: bool,
    focus: Option<bool>,
) -> Element<'_, Message> {
    use rest::{Obstacle, Power};
    // Where something would be damaged, putting it away is the plain answer.
    let blocked = matches!(obstacle, Obstacle::Blocked(_));
    let answer = |words, yes: bool| {
        let style = if yes == blocked { ui::soft } else { ui::solid };
        let style = if matches!(obstacle, Obstacle::Never(_)) {
            ui::soft
        } else {
            style
        };
        button(text(words).size(14).center())
            .width(Fill)
            .padding([8, 4])
            .style(settings::ringed(style, focus == Some(yes)))
            .on_press(Message::Rest(rest::Msg::Answer(yes)))
    };
    let glyph = match power {
        Power::Sleep => g::SLEEP,
        Power::Restart => g::RESTART,
        Power::Off => g::POWER,
    };
    let again = if *power == Power::Sleep {
        "다시 쓰려면 컴퓨터를 직접 깨워야 합니다"
    } else {
        "다시 쓰려면 컴퓨터를 직접 켜야 합니다"
    };
    let (title, why, yes) = match obstacle {
        Obstacle::Far => ("원격 접속이 끊깁니다", again, Some(power.name())),
        Obstacle::Blocked(why) => (power.stopped(), why.as_str(), Some("그래도 하기")),
        Obstacle::Never(why) => (power.stopped(), why.as_str(), None),
    };
    // Both reasons count.
    let also = (remote && blocked && *power != Power::Restart).then_some("이 원격 접속도 끊깁니다");
    let line = |words| ui::prose(words).size(13).style(ui::dim).center();
    let no = if yes.is_some() { "취소" } else { "확인" };
    container(
        column![
            ui::icon(glyph, 28.).style(ui::dim),
            ui::prose(title)
                .size(15)
                .font(ui::MEDIUM)
                .style(ui::strong)
                .center(),
            line(why),
            also.map(line),
            row![answer(no, false), yes.map(|yes| answer(yes, true))].spacing(8),
        ]
        .spacing(10)
        .align_x(Center),
    )
    .padding([12, 9])
    // As tall as the menu, so that a second click does not land beside it and close it.
    .center_y(232)
    .into()
}
fn main() -> anyhow::Result<()> {
    let mut arg = std::env::args().nth(1).unwrap_or_else(|| "run".into());
    if arg == "lock" {
        // Its exit code tells how it went, so nothing may be added to it here.
        let code = lock::run(std::env::args().nth(2).as_deref());
        std::process::exit(code);
    }
    if arg == "--install" || arg == "--dry-run" {
        return install::install(arg == "--dry-run");
    }
    if arg == "--help" {
        println!(
            "niri-desktop [--install|--dry-run|--list|--find WORDS|run|lock|search|control|wifi|bluetooth|calendar|capture|power|settings|wallpaper|guide|close|quit]\n\
             niri-desktop theme [sky|ink|pine|jade|plum|clay] [light|dark]\n\
             niri-desktop brightness-up|brightness-down"
        );
        return Ok(());
    }
    if matches!(arg.as_str(), "brightness-up" | "brightness-down") {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(backlight::step(arg == "brightness-up"))
            .map_err(anyhow::Error::msg);
    }
    if arg == "settings" && std::env::args().nth(2).as_deref() == Some("--write") {
        return settings::write();
    }
    if arg == "--list" || arg == "--find" {
        let words: Vec<_> = std::env::args().skip(2).collect();
        dock::print((arg == "--find").then(|| words.join(" ")).as_deref());
        return Ok(());
    }
    if arg == "theme" {
        let words = std::env::args().skip(2).collect::<Vec<_>>().join(" ");
        if appearance::theme_words(&words).is_none() {
            println!("{}", appearance::theme_list());
            return Ok(());
        }
        arg = format!("theme {words}");
    }
    let path = ipc::socket()?;
    let client = UnixDatagram::unbound()?;
    if arg != "run" {
        // The shell may still be starting, or coming back after a crash.
        for _ in 0..60 {
            if client.send_to(arg.as_bytes(), &path).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        anyhow::bail!("niri-desktop이 실행 중이 아닙니다");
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
            .map(|p| d.zoom(d.size(&p.output), p.panel))
            .unwrap_or(1.)
    })
    .subscription(Desktop::subscription)
    .theme(|d: &Desktop, _| d.style.theme.clone())
    .style(|_, theme| iced::theme::Style {
        // Rounded panels draw their own ground; the surface behind them stays clear.
        background_color: iced::Color::TRANSPARENT,
        text_color: theme.palette().text,
    })
    .settings(Settings {
        default_font: ui::SANS,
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
