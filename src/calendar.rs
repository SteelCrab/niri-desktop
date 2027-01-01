use crate::{Message, ipc};
use chrono::{Datelike, Local, Months, NaiveDate};
use iced::futures::{SinkExt, Stream};
use iced::{
    Alignment, Element, Fill, Subscription, Task,
    widget::{Column, button, column, container, row, scrollable, space, text},
};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};
use zbus::zvariant::OwnedValue;

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    id: u32,
    app: String,
    title: String,
    body: String,
}
type Fields = HashMap<String, OwnedValue>;
fn field(m: &Fields, key: &str) -> String {
    let s = m
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or("");
    s.replace("<b>", "")
        .replace("</b>", "")
        .replace("<i>", "")
        .replace("</i>", "")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
}
async fn fetch(bus: &zbus::Connection) -> zbus::Result<(String, Vec<Note>, bool)> {
    let db = zbus::fdo::DBusProxy::new(bus).await?;
    let name = "org.freedesktop.Notifications";
    let service = db
        .get_name_owner(name.try_into().unwrap())
        .await?
        .to_string();
    let proxy = zbus::Proxy::new(bus, name, "/fr/emersion/Mako", "fr.emersion.Mako").await?;
    let mut notes = BTreeMap::new();
    for method in ["ListHistory", "ListNotifications"] {
        let items: Vec<Fields> = proxy.call(method, &()).await?;
        for m in items {
            let Some(id) = m.get("id").and_then(|v| u32::try_from(v).ok()) else {
                continue;
            };
            notes.insert(
                id,
                Note {
                    id,
                    app: field(&m, "app-name"),
                    title: field(&m, "summary"),
                    body: field(&m, "body"),
                },
            );
        }
    }
    let modes: Vec<String> = proxy.call("ListModes", &()).await.unwrap_or_default();
    Ok((
        service,
        notes.into_values().rev().collect(),
        modes.iter().any(|m| m == "do-not-disturb"),
    ))
}
fn changes() -> impl Stream<Item = Message> {
    iced::stream::channel(4, async move |mut out| {
        let Ok(bus) = zbus::Connection::session().await else {
            return;
        };
        let mut last = None;
        loop {
            if let Ok(value) = fetch(&bus).await
                && last.as_ref() != Some(&value)
            {
                last = Some(value.clone());
                if out
                    .send(Message::Cal(Msg::Updated(value.0, value.1, value.2)))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await
        }
    })
}
pub fn subscription() -> Subscription<Message> {
    Subscription::run(changes)
}
#[derive(Debug, Clone)]
pub enum Msg {
    Move(i32),
    Today,
    Clear,
    Dnd,
    Updated(String, Vec<Note>, bool),
}
pub struct Calendar {
    date: NaiveDate,
    service: String,
    notes: Vec<Note>,
    read: u32,
    hidden: u32,
    dnd: bool,
}
fn first(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap()
}
impl Calendar {
    pub fn new() -> Self {
        Self {
            date: first(Local::now().date_naive()),
            service: String::new(),
            notes: vec![],
            read: 0,
            hidden: 0,
            dnd: false,
        }
    }
    pub fn open(&mut self) {
        self.date = first(Local::now().date_naive());
        self.mark_read();
    }
    pub fn unread(&self) -> usize {
        self.notes.iter().filter(|n| n.id > self.read).count()
    }
    fn mark_read(&mut self) {
        self.read = self.read.max(self.notes.first().map_or(0, |n| n.id));
        let _ = ipc::store(
            "notification-state.json",
            serde_json::json!({"service":self.service,"read":self.read,"hidden":self.hidden})
                .to_string()
                .as_bytes(),
        );
    }
    pub fn update(&mut self, msg: Msg, open: bool) -> Task<Message> {
        match msg {
            Msg::Move(n) => {
                self.date = if n > 0 {
                    self.date.checked_add_months(Months::new(1))
                } else {
                    self.date.checked_sub_months(Months::new(1))
                }
                .unwrap_or(self.date)
            }
            Msg::Today => self.date = first(Local::now().date_naive()),
            Msg::Updated(owner, mut notes, dnd) => {
                if owner != self.service {
                    let last = ipc::read("notification-state.json");
                    self.service = owner;
                    self.read = 0;
                    self.hidden = 0;
                    if last["service"] == self.service {
                        self.read = last["read"].as_u64().unwrap_or_default() as u32;
                        self.hidden = last["hidden"].as_u64().unwrap_or_default() as u32;
                    }
                }
                notes.retain(|n| n.id > self.hidden);
                self.notes = notes;
                self.dnd = dnd;
                if open && self.unread() > 0 {
                    self.mark_read()
                }
            }
            Msg::Clear => {
                self.hidden = self.read;
                self.notes.clear();
                self.mark_read();
                ipc::spawn("makoctl", &["dismiss", "-a"]);
            }
            Msg::Dnd => {
                self.dnd = !self.dnd;
                ipc::spawn("makoctl", &["mode", "-t", "do-not-disturb"]);
            }
        }
        Task::none()
    }
    pub fn view(&self) -> Element<'_, Message> {
        let today = Local::now().date_naive();
        let date = self.date;
        let head = row![
            button("‹")
                .style(button::text)
                .on_press(Message::Cal(Msg::Move(-1))),
            text(date.format("%Y년 %-m월").to_string())
                .width(116)
                .center()
                .size(19),
            button("›")
                .style(button::text)
                .on_press(Message::Cal(Msg::Move(1))),
            space::horizontal(),
            button("오늘")
                .style(button::secondary)
                .on_press(Message::Cal(Msg::Today)),
            button("×").style(button::text).on_press(Message::Close)
        ]
        .align_y(Alignment::Center)
        .spacing(6);
        let labels = row(["일", "월", "화", "수", "목", "금", "토"]
            .into_iter()
            .map(|s| container(text(s).size(13)).center_x(Fill).into()));
        let mut grid = column![head, labels].spacing(7);
        let offset = date.weekday().num_days_from_sunday() as i64;
        for week in 0..6 {
            if date + chrono::Duration::days(week * 7 - offset) >= date + Months::new(1) {
                break;
            }
            let days = (0..7).map(|i| {
                let d = date + chrono::Duration::days(week * 7 + i - offset);
                let num = if d.month() == date.month() {
                    d.day().to_string()
                } else {
                    String::new()
                };
                let mark = container(text(num).size(14)).center(28);
                let mark = if d == today && d.month() == date.month() {
                    mark.style(|t: &iced::Theme| container::Style {
                        border: iced::border::rounded(14),
                        ..container::primary(t)
                    })
                } else {
                    mark
                };
                container(mark).center_x(Fill).into()
            });
            grid = grid.push(row(days));
        }
        let mut list = Column::new().spacing(8);
        if self.notes.is_empty() {
            list = list.push(
                container(text("새 알림이 없습니다").size(14))
                    .center_x(Fill)
                    .padding(24),
            )
        }
        for n in &self.notes {
            list = list.push(
                container(
                    column![
                        text(&n.app).size(12),
                        text(&n.title).size(15),
                        text(&n.body).size(13)
                    ]
                    .spacing(3),
                )
                .padding(10)
                .width(Fill)
                .style(container::rounded_box),
            )
        }
        column![
            grid,
            iced::widget::rule::horizontal(1),
            row![
                text(format!("알림  {}", self.notes.len())).size(16),
                space::horizontal(),
                button(
                    text(if self.dnd {
                        "방해 금지 켜짐"
                    } else {
                        "방해 금지"
                    })
                    .size(13)
                )
                .style(if self.dnd {
                    button::primary
                } else {
                    button::text
                })
                .on_press(Message::Cal(Msg::Dnd)),
                button(text("모두 지우기").size(13))
                    .style(button::text)
                    .on_press_maybe((!self.notes.is_empty()).then_some(Message::Cal(Msg::Clear)))
            ]
            .align_y(Alignment::Center),
            scrollable(list.width(Fill)).height(Fill)
        ]
        .spacing(10)
        .into()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weeks_start_sunday() {
        let d = NaiveDate::from_ymd_opt(2027, 1, 14).unwrap();
        assert_eq!(first(d).weekday().num_days_from_sunday(), 5);
        assert_eq!((first(d) - Months::new(1)).year(), 2026);
    }
}
