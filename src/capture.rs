//! Screenshot menu. niri takes the pictures; this chooses what, when and with the pointer or not.
use crate::{
    ipc,
    ui::{self, g},
};
use iced::{
    Alignment::Center,
    Element, Length, Task,
    widget::{button, column, container, row, rule, text, tooltip},
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Region,
    Window,
    Screen,
}
#[derive(Debug, Clone)]
pub enum Msg {
    Found(Option<String>),
    Shoot(Mode),
    Count(u64),
    Delay(u8),
    Pointer,
    Folder,
    /// The menu is off the screen and the picture may be taken.
    Fire(Mode),
    Close,
}
/// What the shell has to do after a message.
#[derive(Debug, PartialEq)]
pub enum Next {
    Stay,
    Close,
    /// Hide our own surfaces first, then send `Fire`.
    Clear(Mode),
}
pub struct Capture {
    delay: u8,
    pointer: bool,
    window: Option<String>,
    counting: Option<(Mode, u8)>,
    serial: u64,
}
const FILE: &str = "capture.json";

fn current_window(windows: &Value, spaces: &Value) -> Option<(u64, String)> {
    let windows = windows.as_array()?;
    let active = spaces
        .as_array()?
        .iter()
        .find(|w| w["is_focused"] == true)?["id"]
        .as_u64();
    let window = windows
        .iter()
        .find(|w| w["is_focused"] == true)
        .or_else(|| {
            // A menu holding the keyboard leaves no window marked as focused.
            windows
                .iter()
                .filter(|w| w["workspace_id"].as_u64() == active)
                .max_by_key(|w| {
                    let t = &w["focus_timestamp"];
                    (t["secs"].as_u64(), t["nanos"].as_u64())
                })
        })?;
    Some((
        window["id"].as_u64()?,
        window["title"].as_str().unwrap_or_default().to_owned(),
    ))
}
fn find_window() -> Option<(u64, String)> {
    let get = |what| {
        serde_json::from_str::<Value>(&ipc::run("niri", &["msg", "--json", what]))
            .unwrap_or_default()
    };
    current_window(&get("windows"), &get("workspaces"))
}
/// The folder niri saves into, from `screenshot-path` in its configuration.
fn folder(config: &str, home: &std::path::Path) -> Option<PathBuf> {
    let path = config.lines().find_map(|line| {
        line.trim()
            .strip_prefix("screenshot-path")?
            .trim()
            .strip_prefix('"')?
            .split('"')
            .next()
    });
    let path = path.unwrap_or("~/Pictures/Screenshots/x.png");
    let path = match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(path),
    };
    path.parent().map(PathBuf::from)
}
/// niri only creates the last folder of the path, and drops the picture when that fails.
fn ready_folder() -> Option<PathBuf> {
    let config = std::fs::read_to_string(ipc::config().join("config.kdl")).unwrap_or_default();
    let dir = folder(&config, &dirs::home_dir()?)?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}
impl Capture {
    pub fn new() -> Self {
        let saved = ipc::read(FILE);
        Self {
            delay: saved["delay"]
                .as_u64()
                .filter(|d| [0, 3, 10].contains(d))
                .unwrap_or(0) as u8,
            pointer: saved["pointer"].as_bool().unwrap_or(false),
            window: None,
            counting: None,
            serial: 0,
        }
    }
    pub fn counting(&self) -> bool {
        self.counting.is_some()
    }
    pub fn open(&mut self) -> Task<Msg> {
        self.counting = None;
        self.serial += 1;
        Task::perform(
            async {
                tokio::task::spawn_blocking(find_window)
                    .await
                    .ok()
                    .flatten()
            },
            |found| Msg::Found(found.map(|(_, title)| title)),
        )
    }
    pub fn cancel(&mut self) {
        self.counting = None;
        self.serial += 1;
    }
    fn tick(&self) -> Task<Msg> {
        let serial = self.serial;
        Task::perform(
            async { tokio::time::sleep(Duration::from_secs(1)).await },
            move |_| Msg::Count(serial),
        )
    }
    fn save(&self) {
        let state = json!({"delay":self.delay,"pointer":self.pointer});
        ipc::store_later(FILE, state.to_string().into_bytes());
    }
    pub fn update(&mut self, msg: Msg) -> (Task<Msg>, Next) {
        match msg {
            Msg::Found(window) => self.window = window,
            Msg::Shoot(mode) if self.delay == 0 => return (Task::none(), Next::Clear(mode)),
            Msg::Shoot(mode) => {
                self.serial += 1;
                self.counting = Some((mode, self.delay));
                return (self.tick(), Next::Stay);
            }
            Msg::Count(serial) if serial == self.serial => {
                if let Some((mode, left)) = self.counting {
                    if left <= 1 {
                        self.cancel();
                        return (Task::none(), Next::Clear(mode));
                    }
                    self.counting = Some((mode, left - 1));
                    return (self.tick(), Next::Stay);
                }
            }
            Msg::Count(_) => {}
            Msg::Delay(seconds) => {
                self.delay = seconds;
                self.save()
            }
            Msg::Pointer => {
                self.pointer = !self.pointer;
                self.save()
            }
            Msg::Folder => {
                if let Some(dir) = ready_folder() {
                    ipc::spawn("xdg-open", &[&dir.to_string_lossy()]);
                }
                return (Task::none(), Next::Close);
            }
            Msg::Fire(mode) => {
                let pointer = self.pointer;
                std::thread::spawn(move || fire(mode, pointer));
            }
            Msg::Close => return (Task::none(), Next::Close),
        }
        (Task::none(), Next::Stay)
    }
    pub fn view(&self) -> Element<'_, Msg> {
        if let Some((mode, left)) = self.counting {
            return row![
                ui::icon(glyph(mode), 20.).style(ui::dim),
                text(left.to_string())
                    .font(ui::MEDIUM)
                    .size(26)
                    .line_height(1.0)
                    .width(36)
                    .center()
                    .style(ui::strong),
                ui::icon_button(g::CLOSE, "취소", Some(Msg::Close)),
            ]
            .spacing(8)
            .align_y(Center)
            .into();
        }
        let shoot = |mode, name, ready: bool| {
            button(
                column![
                    ui::icon(glyph(mode), 24.).height(26),
                    text(name).size(12.5).line_height(1.2)
                ]
                .spacing(5)
                .align_x(Center)
                .width(68),
            )
            .padding([9, 4])
            .style(ui::ghost)
            .on_press_maybe(ready.then_some(Msg::Shoot(mode)))
        };
        let split = || {
            container(rule::vertical(1).style(|t: &iced::Theme| rule::Style {
                color: ui::Tone::of(t).track,
                radius: 0.into(),
                fill_mode: rule::FillMode::Full,
                snap: true,
            }))
            .height(40)
        };
        let delays = ui::segments([(0, "없음"), (3, "3초"), (10, "10초")].map(|(d, name)| {
            (
                Element::from(text(name).size(13)),
                "",
                self.delay == d,
                Msg::Delay(d),
            )
        }));
        row![
            row![
                shoot(Mode::Region, "영역", true),
                shoot(Mode::Window, "창", self.window.is_some()),
                shoot(Mode::Screen, "화면", true),
            ]
            .spacing(2),
            split(),
            ui::tip(
                row![ui::icon("\u{f051b}", 18.).style(ui::dim), delays]
                    .spacing(7)
                    .align_y(Center),
                "타이머",
                tooltip::Position::Top
            ),
            ui::tip(
                button(ui::icon("\u{f01c0}", 18.).width(20).height(20))
                    .padding(8)
                    .style(ui::round(self.pointer))
                    .on_press(Msg::Pointer),
                if self.pointer {
                    "포인터 숨기기"
                } else {
                    "포인터 표시"
                },
                tooltip::Position::Top
            ),
            split(),
            ui::tip(
                button(ui::icon("\u{f0770}", 19.).width(20).height(20))
                    .padding(8)
                    .style(ui::ghost)
                    .on_press(Msg::Folder),
                "저장 폴더",
                tooltip::Position::Top
            ),
            ui::close(Msg::Close),
        ]
        .spacing(12)
        .align_y(Center)
        .width(Length::Shrink)
        .into()
    }
}
fn glyph(mode: Mode) -> &'static str {
    match mode {
        Mode::Region => "\u{f0a6c}",
        Mode::Window => "\u{f0614}",
        Mode::Screen => "\u{f0379}",
    }
}
fn fire(mode: Mode, pointer: bool) {
    let _ = ready_folder();
    let pointer = if pointer { "true" } else { "false" };
    let mut args = vec!["msg", "action"];
    let id;
    match mode {
        Mode::Region => args.push("screenshot"),
        Mode::Screen => args.push("screenshot-screen"),
        Mode::Window => {
            // niri reports success without a file when there is no window to capture.
            let Some((window, _)) = find_window() else {
                ipc::spawn("notify-send", &["-a", "화면 캡처", "캡처할 창이 없습니다"]);
                return;
            };
            id = window.to_string();
            args.extend(["screenshot-window", "--id", &id]);
        }
    }
    args.extend(["--show-pointer", pointer]);
    ipc::run("niri", &args);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timer_counts_then_clears_the_screen() {
        let mut c = Capture::new();
        c.delay = 3;
        assert_eq!(c.update(Msg::Shoot(Mode::Screen)).1, Next::Stay);
        let serial = c.serial;
        assert_eq!(c.update(Msg::Count(serial)).1, Next::Stay);
        assert_eq!(c.update(Msg::Count(serial)).1, Next::Stay);
        assert_eq!(c.update(Msg::Count(serial)).1, Next::Clear(Mode::Screen));
        assert!(!c.counting());
    }
    #[test]
    fn a_cancelled_timer_never_fires() {
        let mut c = Capture::new();
        c.delay = 3;
        let _ = c.update(Msg::Shoot(Mode::Region));
        let old = c.serial;
        c.cancel();
        let _ = c.update(Msg::Shoot(Mode::Region));
        assert_eq!(c.update(Msg::Count(old)).1, Next::Stay);
        assert_eq!(c.counting, Some((Mode::Region, 3)));
    }
    #[test]
    fn finds_the_window_behind_a_menu() {
        let spaces = json!([{"id":1,"is_focused":false},{"id":2,"is_focused":true}]);
        let window = |id, space, secs| {
            json!({"id":id,"title":"t","workspace_id":space,"is_focused":false,
                   "focus_timestamp":{"secs":secs,"nanos":0}})
        };
        let all = json!([window(7, 1, 99), window(8, 2, 5), window(9, 2, 6)]);
        assert_eq!(current_window(&all, &spaces).unwrap().0, 9);
        assert!(current_window(&json!([window(7, 1, 99)]), &spaces).is_none());
    }
    #[test]
    fn save_folder_follows_the_niri_setting() {
        let home = std::path::Path::new("/home/me");
        let at = |s| folder(s, home).unwrap();
        assert_eq!(
            at("// x\nscreenshot-path \"~/사진/a %Y.png\"\n"),
            PathBuf::from("/home/me/사진")
        );
        assert_eq!(
            at("screenshot-path null"),
            home.join("Pictures/Screenshots")
        );
    }
}
