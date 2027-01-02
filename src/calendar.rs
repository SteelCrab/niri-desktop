//! Month view with the notifications below it. mako keeps the notifications; this
//! remembers which ones were read or removed and when each one arrived.
use crate::{
    Message, ipc, tray,
    ui::{self, g},
};
use chrono::{DateTime, Datelike, Local, Months, NaiveDate, TimeDelta};
use iced::{
    Alignment::Center,
    Element, Fill, Length, Subscription, Task, border,
    futures::{FutureExt, SinkExt, Stream, StreamExt, channel::mpsc, stream},
    mouse::ScrollDelta,
    widget::{button, column, container, mouse_area, row, space, text, tooltip::Position},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};
use zbus::{MessageStream, fdo, zvariant::OwnedValue};

const SERVICE: &str = "org.freedesktop.Notifications";
const STATE: &str = "notification-state.json";
/// What the bar asks for to show the month under the clock instead of words.
pub const PEEK: &str = "\u{1}month";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Note {
    id: u32,
    app: String,
    title: String,
    body: String,
    icon: Option<PathBuf>,
    /// Desktop entry of the sender, if it named one.
    desktop: String,
    /// Not dismissed or expired yet, so its actions still work.
    live: bool,
    action: bool,
}
impl Note {
    /// Something happens when it is clicked.
    fn opens(&self) -> bool {
        self.live && self.action || !self.desktop.is_empty()
    }
}

// ---- words ---------------------------------------------------------------------
/// Removes the markup notifications may carry. Entities are decoded once, after the tags are
/// gone, so an escaped tag stays visible as text.
pub fn plain(source: &str, tags: &[&str]) -> String {
    let mut bare = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(at) = rest.find('<') {
        bare.push_str(&rest[..at]);
        let inner = &rest[at + 1..];
        let name = inner
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_lowercase();
        match inner.find('>') {
            Some(end) if tags.contains(&name.as_str()) => {
                if matches!(name.as_str(), "br" | "p" | "div" | "tr" | "li") {
                    bare.push('\n');
                }
                rest = &inner[end + 1..];
            }
            _ => {
                bare.push('<');
                rest = inner;
            }
        }
    }
    bare.push_str(rest);

    let mut words = String::with_capacity(bare.len());
    let mut rest = bare.as_str();
    while let Some(at) = rest.find('&') {
        words.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest.find(';').filter(|end| *end < 12).and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                code => {
                    let code = code.strip_prefix('#')?;
                    char::from_u32(match code.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => code.parse().ok()?,
                    })?
                }
            };
            Some((c, end + 1))
        });
        let (c, used) = known.unwrap_or(('&', 1));
        words.push(c);
        rest = &rest[used..];
    }
    words.push_str(rest);
    words
}
fn one_line(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect()
}
/// What niri says after a screenshot, as in config/mako/config.
fn korean(words: &str) -> &str {
    match words {
        "Screenshot captured" => "화면을 캡처했습니다",
        "You can paste the image from the clipboard." => "바로 붙여넣을 수 있습니다",
        _ => words,
    }
}
/// Width of a character in Noto Sans CJK KR, in em.
fn em(c: char) -> f32 {
    match c {
        ' ' => 0.23,
        'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 0.29,
        'f' | 'r' | 't' | '(' | ')' | '[' | ']' | '-' | '/' => 0.37,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.9,
        'A'..='Z' => 0.67,
        '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7a3}' => 0.92,
        c if c >= '\u{2e80}' => 1.,
        _ => 0.57,
    }
}
/// Cuts text to `lines` lines of `room` em, wrapping as the renderer does. iced has no ellipsis.
pub fn fit(words: &str, room: f32, lines: u32) -> String {
    let cut = |reserve: f32| {
        let (mut line, mut used, mut out) = (1, 0., String::new());
        for word in words.split_whitespace() {
            if used > 0. {
                let wide: f32 = word.chars().map(em).sum();
                if used + em(' ') + wide > room && line < lines {
                    line += 1;
                    used = 0.;
                } else {
                    used += em(' ');
                }
                out.push(' ');
            }
            for c in word.chars() {
                let edge = if line == lines { room - reserve } else { room };
                if used > 0. && used + em(c) > edge {
                    if line == lines {
                        return (format!("{}…", out.trim_end()), false);
                    }
                    line += 1;
                    used = 0.;
                }
                used += em(c);
                out.push(c);
            }
        }
        (out, true)
    };
    match cut(0.) {
        (all, true) => all,
        _ => cut(1.).0,
    }
}

// ---- mako ------------------------------------------------------------------------
type Fields = HashMap<String, OwnedValue>;
fn field<'a>(m: &'a Fields, key: &str) -> &'a str {
    m.get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
}
fn note(m: &Fields, live: bool) -> Option<Note> {
    let app = one_line(field(m, "app-name"));
    let desktop = field(m, "desktop-entry").trim_end_matches(".desktop");
    let picture = field(m, "app-icon");
    let dashed = app.to_lowercase().replace(' ', "-");
    let icon = [
        picture.strip_prefix("file://").unwrap_or(picture),
        desktop,
        &app,
        &dashed,
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .find_map(tray::named);
    Some(Note {
        id: u32::try_from(m.get("id")?).ok()?,
        title: one_line(korean(field(m, "summary"))),
        body: one_line(&plain(
            korean(field(m, "body")),
            &["b", "i", "u", "a", "img"],
        )),
        icon,
        desktop: if desktop.starts_with('-') || desktop.contains('/') {
            String::new()
        } else {
            desktop.into()
        },
        live,
        action: m
            .get("actions")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| HashMap::<String, String>::try_from(v).ok())
            .is_some_and(|a| a.contains_key("default")),
        app,
    })
}
async fn fetch(bus: &zbus::Connection) -> zbus::Result<(String, Vec<Note>, bool)> {
    let db = fdo::DBusProxy::new(bus).await?;
    let owner = db.get_name_owner(SERVICE.try_into().unwrap()).await?;
    // Owner names and notification numbers start over with every session bus.
    let service = format!("{} {owner}", *db.get_id().await?);
    let mako = zbus::Proxy::new(bus, SERVICE, "/fr/emersion/Mako", "fr.emersion.Mako").await?;
    let mut notes = BTreeMap::new();
    for (method, live) in [("ListHistory", false), ("ListNotifications", true)] {
        let items: Vec<Fields> = mako.call(method, &()).await?;
        notes.extend(
            items
                .iter()
                .filter_map(|m| note(m, live))
                .map(|n| (n.id, n)),
        );
    }
    let modes: Vec<String> = mako.call("ListModes", &()).await.unwrap_or_default();
    Ok((
        service,
        notes.into_values().rev().collect(),
        modes.iter().any(|m| m == "do-not-disturb"),
    ))
}
/// mako has no signal for a new notification, so watch the calls that create them.
async fn arrivals() -> zbus::Result<MessageStream> {
    let bus = zbus::Connection::session().await?;
    let rule = "type='method_call',interface='org.freedesktop.Notifications',member='Notify'";
    fdo::MonitoringProxy::new(&bus)
        .await?
        .become_monitor(&[rule.try_into()?], 0)
        .await?;
    Ok(MessageStream::from(bus))
}
async fn follow(out: &mut mpsc::Sender<Message>) -> zbus::Result<()> {
    let bus = zbus::Connection::session().await?;
    let mut wakes = Vec::new();
    for rule in [
        "type='signal',interface='org.freedesktop.Notifications',member='NotificationClosed'",
        // Do not disturb.
        "type='signal',path='/fr/emersion/Mako',member='PropertiesChanged'",
        "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.Notifications'",
    ] {
        wakes.push(MessageStream::for_match_rule(rule, &bus, Some(32)).await?);
    }
    // Without the right to watch calls, look again now and then.
    let rest = match arrivals().await {
        Ok(calls) => {
            wakes.push(calls);
            Duration::from_secs(3600)
        }
        Err(_) => Duration::from_secs(4),
    };
    let mut wakes = stream::select_all(wakes);
    let mut last = None;
    while !out.is_closed() {
        if let Ok(Ok(value)) = timeout(Duration::from_secs(3), fetch(&bus)).await
            && last.as_ref() != Some(&value)
        {
            last = Some(value.clone());
            let (owner, notes, dnd) = value;
            if out
                .send(Message::Cal(Msg::Updated(owner, notes, dnd)))
                .await
                .is_err()
            {
                break;
            }
        }
        if let Ok(None) = timeout(rest, wakes.next()).await {
            break;
        }
        // A burst is one change.
        sleep(Duration::from_millis(50)).await;
        while let Some(Some(_)) = wakes.next().now_or_never() {}
    }
    Ok(())
}
fn changes() -> impl Stream<Item = Message> {
    iced::stream::channel(4, async move |mut out| {
        while !out.is_closed() {
            let _ = follow(&mut out).await;
            sleep(Duration::from_secs(5)).await
        }
    })
}
pub fn subscription() -> Subscription<Message> {
    Subscription::run(changes)
}
/// The window of an application that was used last.
fn window_of(windows: &Value, entry: &str) -> Option<u64> {
    let entry = entry.to_lowercase();
    windows
        .as_array()?
        .iter()
        .filter(|w| {
            let app = w["app_id"].as_str().unwrap_or_default().to_lowercase();
            !app.is_empty() && (app == entry || entry.rsplit('.').next() == Some(&app))
        })
        .max_by_key(|w| {
            let at = &w["focus_timestamp"];
            (at["secs"].as_u64(), at["nanos"].as_u64())
        })?["id"]
        .as_u64()
}
/// Runs the action of a notification, or brings its application forward when it is too late for that.
fn answer(note: &Note) {
    let id = note.id.to_string();
    if note.live && note.action {
        ipc::run("makoctl", &["invoke", "-n", &id]);
    } else {
        let windows = ipc::run("niri", &["msg", "--json", "windows"]);
        match window_of(
            &serde_json::from_str(&windows).unwrap_or_default(),
            &note.desktop,
        ) {
            Some(window) => {
                let window = window.to_string();
                ipc::run("niri", &["msg", "action", "focus-window", "--id", &window]);
            }
            None => ipc::spawn("gtk-launch", &[&note.desktop]),
        }
    }
    if note.live {
        ipc::run("makoctl", &["dismiss", "-n", &id]);
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    Move(i32),
    Today,
    Wheel(ScrollDelta),
    /// The pointer rests on the clock.
    Peek,
    Clear,
    Dnd,
    /// The pointer entered or left one.
    Over(u32, bool),
    Dismiss(u32),
    Open(u32),
    /// Show all of a long text, or cut it again.
    Unfold(u32),
    Updated(String, Vec<Note>, bool),
}
pub struct Calendar {
    date: NaiveDate,
    wheel: tray::Wheel,
    service: String,
    notes: Vec<Note>,
    read: u32,
    /// Everything up to this number was cleared.
    hidden: u32,
    /// Removed one by one. mako keeps its own history and cannot forget an entry.
    gone: BTreeSet<u32>,
    times: BTreeMap<u32, i64>,
    dnd: bool,
    over: Option<u32>,
    unfolded: Option<u32>,
}
fn first(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap()
}
fn today() -> NaiveDate {
    Local::now().date_naive()
}
fn clock(at: i64) -> Option<String> {
    let at = DateTime::from_timestamp(at, 0)?.with_timezone(&Local);
    Some(match (today() - at.date_naive()).num_days() {
        0 => at.format("%H:%M").to_string(),
        1 => "어제".into(),
        _ => at.format("%-m/%-d").to_string(),
    })
}
impl Calendar {
    pub fn new() -> Self {
        Self {
            date: first(today()),
            wheel: Default::default(),
            service: String::new(),
            notes: vec![],
            read: 0,
            hidden: 0,
            gone: BTreeSet::new(),
            times: BTreeMap::new(),
            dnd: false,
            over: None,
            unfolded: None,
        }
    }
    pub fn open(&mut self) {
        self.date = first(today());
        self.over = None;
        self.unfolded = None;
        self.mark_read();
        self.save();
    }
    pub fn unread(&self) -> usize {
        self.notes.iter().filter(|n| n.id > self.read).count()
    }
    pub fn dnd(&self) -> bool {
        self.dnd
    }
    fn mark_read(&mut self) {
        self.read = self.read.max(self.notes.first().map_or(0, |n| n.id));
    }
    fn save(&self) {
        let state = json!({"service": self.service, "read": self.read, "hidden": self.hidden,
            "gone": self.gone, "times": self.times});
        ipc::store_later(STATE, state.to_string().into_bytes());
    }
    /// The notification daemon is another one than before.
    fn restore(&mut self, owner: String, last: &Value) {
        // The first version kept only the name on the bus, such as ":1.62".
        let known = last["service"]
            .as_str()
            .is_some_and(|s| s == owner || s.starts_with(':') && owner.ends_with(&format!(" {s}")));
        let number = |key: &str| last[key].as_u64().filter(|_| known).unwrap_or_default() as u32;
        self.read = number("read");
        self.hidden = number("hidden");
        let kept = |key: &str| known.then(|| last[key].clone());
        self.gone = kept("gone")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        self.times = kept("times")
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        self.service = owner;
        self.notes.clear();
    }
    /// `now` is the arrival time of anything new, or nothing when the list was not watched before.
    fn accept(&mut self, mut notes: Vec<Note>, now: Option<i64>) {
        self.gone.retain(|id| notes.iter().any(|n| n.id == *id));
        notes.retain(|n| n.id > self.hidden && !self.gone.contains(&n.id));
        self.times.retain(|id, _| notes.iter().any(|n| n.id == *id));
        if let Some(now) = now {
            for n in &notes {
                let same =
                    |old: &&Note| old.id == n.id && old.title == n.title && old.body == n.body;
                if !self.notes.iter().any(|old| same(&old)) {
                    self.times.insert(n.id, now);
                }
            }
        }
        self.notes = notes;
    }
    fn take(&mut self, id: u32) -> Option<Note> {
        let at = self.notes.iter().position(|n| n.id == id)?;
        self.gone.insert(id);
        let note = self.notes.remove(at);
        // The pointer now rests on the one that moved up.
        self.over = self
            .over
            .and_then(|_| self.notes.get(at).map(|next| next.id));
        Some(note)
    }
    fn clear(&mut self) {
        self.mark_read();
        self.hidden = self
            .hidden
            .max(self.notes.first().map_or(0, |newest| newest.id));
        self.notes.clear();
        self.times.clear();
    }
    fn turn(&mut self, months: i32) {
        let by = Months::new(months.unsigned_abs());
        self.date = if months > 0 {
            self.date.checked_add_months(by)
        } else {
            self.date.checked_sub_months(by)
        }
        .unwrap_or(self.date)
    }
    pub fn update(&mut self, msg: Msg, open: bool) -> Task<Message> {
        match msg {
            Msg::Move(n) => self.turn(n),
            Msg::Wheel(delta) => {
                let (_, down) = self.wheel.turn(delta, Instant::now());
                self.turn(down)
            }
            Msg::Today => self.date = first(today()),
            Msg::Peek => {
                if !open {
                    self.date = first(today())
                }
            }
            Msg::Updated(owner, notes, dnd) => {
                let watched = owner == self.service;
                if !watched {
                    self.restore(owner, &ipc::read(STATE));
                }
                let before = (self.read, self.times.clone());
                self.accept(notes, watched.then(|| Local::now().timestamp()));
                self.dnd = dnd;
                if open {
                    self.mark_read()
                }
                if before != (self.read, self.times.clone()) {
                    self.save()
                }
            }
            Msg::Clear => {
                self.clear();
                self.save();
                ipc::spawn("makoctl", &["dismiss", "-a"]);
            }
            Msg::Dnd => {
                self.dnd = !self.dnd;
                ipc::spawn("makoctl", &["mode", "-t", "do-not-disturb"]);
            }
            Msg::Over(id, true) => self.over = Some(id),
            // Moving up, the next one is entered before this one is left.
            Msg::Over(id, false) => self.over = self.over.filter(|over| *over != id),
            Msg::Unfold(id) => self.unfolded = (self.unfolded != Some(id)).then_some(id),
            Msg::Dismiss(id) => {
                if let Some(note) = self.take(id) {
                    self.save();
                    if note.live {
                        ipc::spawn("makoctl", &["dismiss", "-n", &id.to_string()]);
                    }
                }
            }
            Msg::Open(id) => {
                if let Some(note) = self.take(id) {
                    self.save();
                    let work = async move {
                        let _ = tokio::task::spawn_blocking(move || answer(&note)).await;
                    };
                    return Task::batch([
                        Task::done(Message::Close),
                        Task::perform(work, |_| Message::Idle),
                    ]);
                }
            }
        }
        Task::none()
    }
    // ---- views -----------------------------------------------------------------
    fn name(&self) -> String {
        self.date.format("%Y년 %-m월").to_string()
    }
    /// Always six weeks, so the panel keeps its height while the months go by.
    fn grid(&self, tall: f32, size: f32) -> Element<'_, Message> {
        let now = today();
        let start =
            self.date - TimeDelta::days(i64::from(self.date.weekday().num_days_from_sunday()));
        let week = |day: usize| match day {
            0 => ui::bad,
            6 => ui::blue,
            _ => ui::dim as fn(&iced::Theme) -> text::Style,
        };
        let names = ["일", "월", "화", "수", "목", "금", "토"];
        let mut grid = column![row(names.into_iter().enumerate().map(|(i, name)| {
            container(text(name).size(size - 2.).style(week(i)))
                .center_x(Fill)
                .height(tall - 6.)
                .into()
        }))];
        for w in 0..6 {
            grid = grid.push(row((0..7).map(|i| {
                let d = start + TimeDelta::days(w * 7 + i);
                let number = text(d.day()).size(size).line_height(1.);
                let day = container(match i {
                    _ if d == now && d.month() == self.date.month() => number.font(ui::MEDIUM),
                    _ if d.month() != self.date.month() => number.style(ui::faint),
                    0 | 6 => number.style(week(i as usize)),
                    _ => number,
                })
                .center(tall - 3.);
                container(if d == now && d.month() == self.date.month() {
                    day.style(|theme: &iced::Theme| {
                        let t = ui::Tone::of(theme);
                        container::Style {
                            background: Some(t.accent.into()),
                            text_color: Some(t.on),
                            border: border::rounded(99),
                            ..Default::default()
                        }
                    })
                } else {
                    day
                })
                .center_x(Fill)
                .center_y(tall)
                .into()
            })));
        }
        grid.into()
    }
    /// The month alone, shown while the pointer rests on the clock.
    pub fn peek(&self) -> Element<'_, Message> {
        container(
            column![
                text(self.name())
                    .font(ui::MEDIUM)
                    .size(14.5)
                    .style(ui::strong)
                    .width(Fill)
                    .center(),
                self.grid(28., 13.5)
            ]
            .spacing(8),
        )
        .width(262)
        .padding([12, 12])
        .style(|theme: &iced::Theme| ui::panel_radius(theme, 14.))
        .into()
    }
    fn entry<'a>(&'a self, n: &'a Note) -> Element<'a, Message> {
        let msg = |m: Msg| Message::Cal(m);
        let hot = self.over == Some(n.id);
        let (name, words) = if n.title.is_empty() {
            (&n.app, &n.body)
        } else {
            (&n.title, &n.body)
        };
        let short = fit(words, 19., 3);
        let long = short != *words;
        let corner: Element<'_, Message> = if hot {
            button(ui::icon(g::CLOSE, 14.).width(22).height(22))
                .padding(0)
                .style(ui::ghost)
                .on_press(msg(Msg::Dismiss(n.id)))
                .into()
        } else {
            text(
                self.times
                    .get(&n.id)
                    .and_then(|at| clock(*at))
                    .unwrap_or_default(),
            )
            .size(12)
            .style(ui::dim)
            .into()
        };
        let mut lines = column![
            row![
                text(fit(name, 14.4, 1))
                    .font(ui::MEDIUM)
                    .size(14)
                    .style(ui::strong)
                    .wrapping(text::Wrapping::None)
                    .width(Fill),
                container(corner).align_right(38).center_y(22)
            ]
            .spacing(6)
            .align_y(Center)
        ]
        .spacing(1);
        if !words.is_empty() {
            lines = lines.push(
                ui::prose(if self.unfolded == Some(n.id) {
                    words
                } else {
                    &short
                })
                .size(13)
                .style(ui::dim)
                .width(Fill),
            );
        }
        let sender = matches!(n.app.as_str(), "" | "notify-send");
        let face: Element<'_, Message> = match &n.icon {
            Some(file) => tray::picture(file, 28.),
            None if sender => container(ui::icon(g::BELL, 16.).style(ui::dim))
                .center(28)
                .into(),
            None => ui::app_icon(None, &n.app, 28.),
        };
        let face = if sender {
            face
        } else {
            ui::tip(face, n.app.as_str(), Position::Right)
        };
        let body = row![face, lines].spacing(10);
        let act = if n.opens() {
            Some(Msg::Open(n.id))
        } else {
            long.then_some(Msg::Unfold(n.id))
        };
        let body: Element<'_, Message> = match act {
            Some(act) => button(body)
                .padding([8, 8])
                .width(Fill)
                .style(ui::ghost)
                .on_press(msg(act))
                .into(),
            None => container(body).padding([8, 8]).width(Fill).into(),
        };
        mouse_area(body)
            .on_enter(msg(Msg::Over(n.id, true)))
            .on_exit(msg(Msg::Over(n.id, false)))
            .into()
    }
    pub fn view(&self) -> Element<'_, Message> {
        let msg = |m: Msg| Message::Cal(m);
        let mut head = row![ui::title(self.name()).width(Fill)]
            .spacing(2)
            .align_y(Center);
        if self.date != first(today()) {
            head = head.push(
                button(text("오늘").size(13))
                    .padding([5, 10])
                    .style(ui::ghost)
                    .on_press(msg(Msg::Today)),
            );
        }
        head = head
            .push(ui::icon_button(
                g::LEFT,
                "이전 달",
                Some(msg(Msg::Move(-1))),
            ))
            .push(ui::icon_button(
                g::RIGHT,
                "다음 달",
                Some(msg(Msg::Move(1))),
            ));
        let month = mouse_area(
            column![
                container(head).padding(iced::Padding::ZERO.left(8)),
                self.grid(34., 14.)
            ]
            .spacing(8),
        )
        .on_scroll(move |delta| msg(Msg::Wheel(delta)));

        let mut bar = row![ui::heading("알림")].spacing(6).align_y(Center);
        if !self.notes.is_empty() {
            bar = bar.push(text(self.notes.len()).size(13).style(ui::dim));
        }
        bar = bar.push(space::horizontal()).push(ui::tip(
            button(
                ui::icon(if self.dnd { g::BELL_OFF } else { g::BELL }, 17.)
                    .style(if self.dnd { ui::accent } else { ui::dim })
                    .width(18)
                    .height(18),
            )
            .padding(7)
            .style(ui::pick(self.dnd))
            .on_press(msg(Msg::Dnd)),
            if self.dnd {
                "방해 금지 끄기"
            } else {
                "방해 금지"
            },
            Position::Bottom,
        ));
        // Stays in place when there is nothing left, or a second click would hit its neighbour.
        bar = bar.push(ui::icon_button(
            g::TRASH,
            "모두 지우기",
            (!self.notes.is_empty()).then_some(msg(Msg::Clear)),
        ));
        let notes: Element<'_, Message> = if self.notes.is_empty() {
            let glyph = if self.dnd { g::BELL_OFF } else { g::BELL };
            container(
                row![
                    ui::icon(glyph, 15.).style(ui::faint),
                    text(if self.dnd {
                        "방해 금지 중입니다"
                    } else {
                        "새 알림이 없습니다"
                    })
                    .size(13)
                    .style(ui::dim)
                ]
                .spacing(7)
                .align_y(Center),
            )
            .center_x(Fill)
            .center_y(44)
            .into()
        } else {
            let mut list = column![];
            for (i, n) in self.notes.iter().enumerate() {
                if i > 0 {
                    list = list.push(container(ui::divider()).padding([0, 8]));
                }
                list = list.push(self.entry(n));
            }
            container(ui::scrolling(list.width(Fill)))
                .max_height(300)
                .padding(4)
                .width(Fill)
                .style(ui::well)
                .into()
        };
        column![
            month,
            ui::gap(Length::Fixed(10.)),
            ui::divider(),
            ui::gap(Length::Fixed(6.)),
            container(bar).padding(iced::Padding::ZERO.left(8)),
            ui::gap(Length::Fixed(4.)),
            notes
        ]
        .into()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn note(id: u32, title: &str) -> Note {
        Note {
            id,
            title: title.into(),
            ..Default::default()
        }
    }
    fn ids(cal: &Calendar) -> Vec<u32> {
        cal.notes.iter().map(|n| n.id).collect()
    }
    #[test]
    fn weeks_start_sunday() {
        let d = NaiveDate::from_ymd_opt(2027, 1, 14).unwrap();
        assert_eq!(first(d).weekday().num_days_from_sunday(), 5);
        assert_eq!((first(d) - Months::new(1)).year(), 2026);
    }
    #[test]
    fn markup_is_removed_and_entities_are_decoded_once() {
        let body = |s| plain(s, &["b", "i", "u", "a", "img"]);
        assert_eq!(
            body(r#"<b>굵게</b> <a href="https://x.y/?a=1&b=2">링크</a> &quot;&#39;&#x41;&nbsp;"#),
            "굵게 링크 \"'A "
        );
        assert_eq!(body("&amp;lt;b&amp;gt; &lt;b&gt;"), "&lt;b&gt; <b>");
        assert_eq!(
            body("1 < 2 && a <3 <body> &nope; &"),
            "1 < 2 && a <3 <body> &nope; &"
        );
        assert_eq!(body("<IMG src='a'/>끝 <b"), "끝 <b");
        assert_eq!(plain("한 줄<br/>두 줄", &["br"]), "한 줄\n두 줄");
        assert_eq!(body("&한글은;글자입니다;"), "&한글은;글자입니다;");
    }
    #[test]
    fn long_text_ends_with_an_ellipsis() {
        assert_eq!(fit("짧은 글", 10., 1), "짧은 글");
        assert_eq!(fit("가나다라마바사", 5., 1), "가나다라…");
        assert_eq!(fit("가나다 라마바 사아자", 3., 3), "가나다 라마바 사아자");
        assert_eq!(fit("가나다 라마바 사아자차", 3., 3), "가나다 라마바 사아…");
        // A word longer than the line is broken, like the renderer does.
        assert_eq!(fit("가나다라마바", 3., 2), "가나다라마바");
        assert_eq!(fit("", 3., 2), "");
    }
    #[test]
    fn removed_notifications_stay_away() {
        let mut cal = Calendar::new();
        let all = || vec![note(4, "d"), note(3, "c"), note(2, "b"), note(1, "a")];
        cal.accept(all(), None);
        assert_eq!(cal.unread(), 4);
        assert_eq!(cal.take(3).unwrap().title, "c");
        assert!(cal.take(3).is_none());
        cal.accept(all(), Some(50));
        assert_eq!(ids(&cal), [4, 2, 1]);

        // Clearing covers notifications that were never marked as read.
        cal.clear();
        assert_eq!(cal.unread(), 0);
        let mut more = all();
        more.insert(0, note(5, "e"));
        cal.accept(more, Some(60));
        assert_eq!(ids(&cal), [5]);
        assert_eq!(cal.times, BTreeMap::from([(5, 60)]));

        // mako dropped it from its history: nothing to remember any more.
        cal.accept(vec![note(5, "e")], Some(70));
        assert!(cal.gone.is_empty());
        assert_eq!(cal.times[&5], 60);
        cal.accept(vec![note(5, "changed")], Some(80));
        assert_eq!(cal.times[&5], 80);
    }
    #[test]
    fn state_belongs_to_one_daemon() {
        let mut cal = Calendar::new();
        let last = json!({"service":"bus :1.4","read":7,"hidden":3,"gone":[5],"times":{"6":99}});
        cal.restore("bus :1.4".into(), &last);
        cal.accept(
            vec![note(8, "h"), note(6, "f"), note(5, "e"), note(2, "b")],
            None,
        );
        assert_eq!(ids(&cal), [8, 6]);
        assert_eq!(cal.unread(), 1);
        assert_eq!(cal.times, BTreeMap::from([(6, 99)]));
        cal.restore("bus :1.9".into(), &last);
        cal.accept(vec![note(2, "new")], None);
        assert_eq!((ids(&cal), cal.unread()), (vec![2], 1));
        // The file of the first version, read by a shell that replaced it in the same session.
        let first = json!({"service":":1.4","read":7,"hidden":3});
        cal.restore("bus :1.4".into(), &first);
        assert_eq!((cal.read, cal.hidden), (7, 3));
        cal.restore("bus :1.14".into(), &first);
        assert_eq!((cal.read, cal.hidden), (0, 0));
        cal.restore("bus :1.9".into(), &Value::Null);
        assert_eq!(cal.read, 0);
    }
    #[test]
    fn the_last_used_window_of_the_sender_is_found() {
        let all = json!([
            {"id":1,"app_id":"google-chrome","focus_timestamp":{"secs":5,"nanos":1}},
            {"id":2,"app_id":"Google-chrome","focus_timestamp":{"secs":9,"nanos":0}},
            {"id":3,"app_id":"nautilus","focus_timestamp":null},
            {"id":4,"app_id":""}
        ]);
        assert_eq!(window_of(&all, "google-chrome"), Some(2));
        assert_eq!(window_of(&all, "org.gnome.Nautilus"), Some(3));
        assert_eq!(window_of(&all, "slack"), None);
        assert_eq!(window_of(&Value::Null, "slack"), None);
    }
}
