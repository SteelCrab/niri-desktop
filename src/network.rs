//! Read-only NetworkManager snapshots. Profile changes require an explicit
//! action in the connection editor. Quick connect is owned by Control.
use iced::widget::{button, column, container, pick_list, row, text};
use iced::{Alignment, Element, Fill, Font, Task};
use std::{
    fmt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub enum Msg {
    Refresh,
    Loaded(Instant, Option<Box<Snapshot>>),
    Select(Profile),
    Edit(Kind),
    Create(Kind),
    Confirm,
    Cancel,
    Wifi,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Wifi,
    Wired,
}

impl Kind {
    fn setting(self) -> &'static str {
        match self {
            Self::Wifi => "802-11-wireless",
            Self::Wired => "802-3-ethernet",
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct Profile {
    kind: Kind,
    name: String,
    uuid: String,
    active: bool,
}

// Avoid including connection names, addresses or IDs in event diagnostics.
impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.active {
            f.write_str("● ")?;
        }
        write!(f, "{}", self.name)
    }
}

#[derive(Clone, Default)]
struct Device {
    name: String,
    connection: String,
    uuid: String,
    state: u16,
    unplugged: bool,
    addresses: Vec<String>,
    gateways: Vec<String>,
    dns: Vec<String>,
}

impl Device {
    fn state(&self) -> &'static str {
        match self.state {
            10 => "관리 안 됨",
            20 | 30 if self.unplugged => "케이블 분리됨",
            20 => "사용할 수 없음",
            30 => "연결 안 됨",
            60 => "인증 필요",
            40..=90 => "연결 중",
            100 => "연결됨",
            110 => "연결 해제 중",
            120 => "연결 실패",
            _ => "상태 미확인",
        }
    }
}

#[derive(Clone, Default)]
struct Group {
    devices: Vec<Device>,
    profiles: Vec<Profile>,
    selected: Option<usize>,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    wifi: Group,
    wired: Group,
    radio: &'static str,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Snapshot { .. }")
    }
}

impl Snapshot {
    fn group(&self, kind: Kind) -> &Group {
        match kind {
            Kind::Wifi => &self.wifi,
            Kind::Wired => &self.wired,
        }
    }
}

fn unescape(s: &str) -> String {
    let mut chars = s.chars();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        let c = if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        };
        if !c.is_control() {
            result.push(c);
        }
    }
    result
}

fn valid_uuid(uuid: &str) -> bool {
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn parse(devices: &str, profiles: &str, radio: &str) -> Snapshot {
    let mut data = Snapshot {
        radio: match radio.trim() {
            "enabled:enabled" => "켜짐",
            "enabled:disabled" => "꺼짐",
            v if v.starts_with("disabled:") => "하드웨어 차단",
            _ => "",
        },
        ..Snapshot::default()
    };
    for block in devices.split("\n\n") {
        let mut d = Device::default();
        let mut kind = "";
        for line in block.lines() {
            let Some((field, value)) = line.split_once(':') else {
                continue;
            };
            if value.is_empty() || value == "--" {
                continue;
            }
            match field.split('[').next().unwrap_or_default() {
                "GENERAL.DEVICE" => d.name = unescape(value),
                "GENERAL.TYPE" => kind = value,
                "GENERAL.STATE" => {
                    d.state = value
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_default()
                }
                "GENERAL.CONNECTION" => d.connection = unescape(value),
                "GENERAL.CON-UUID" => d.uuid = value.into(),
                "WIRED-PROPERTIES.CARRIER" => d.unplugged = value == "off",
                "IP4.ADDRESS" | "IP6.ADDRESS" => d.addresses.push(unescape(value)),
                "IP4.GATEWAY" | "IP6.GATEWAY" => d.gateways.push(unescape(value)),
                "IP4.DNS" | "IP6.DNS" => d.dns.push(unescape(value)),
                _ => {}
            }
        }
        match kind {
            "ethernet" => data.wired.devices.push(d),
            "wifi" => data.wifi.devices.push(d),
            _ => {}
        }
    }
    for line in profiles.lines() {
        let Some((ty, rest)) = line.split_once(':') else {
            continue;
        };
        let Some((uuid, name)) = rest.split_once(':') else {
            continue;
        };
        if !valid_uuid(uuid) {
            continue;
        }
        let (kind, group) = match ty {
            "802-11-wireless" | "wifi" => (Kind::Wifi, &mut data.wifi),
            "802-3-ethernet" | "ethernet" => (Kind::Wired, &mut data.wired),
            _ => continue,
        };
        let active = group.devices.iter().any(|d| d.uuid == uuid);
        group.profiles.push(Profile {
            kind,
            uuid: uuid.to_owned(),
            name: unescape(name),
            active,
        });
    }
    for g in [&mut data.wired, &mut data.wifi] {
        g.profiles.sort_by_key(|p| !p.active);
        g.selected = (!g.profiles.is_empty()).then_some(0);
    }
    data
}

async fn query(fields: &str, args: &[&str]) -> Option<String> {
    let mut cmd = tokio::process::Command::new("nmcli");
    cmd.env("LC_ALL", "C.UTF-8")
        .args(["-t", "--colors", "no", "-f", fields])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn snapshot() -> Option<Box<Snapshot>> {
    let (devices, profiles, radio) = tokio::join!(
        query(
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,GENERAL.CON-UUID,WIRED-PROPERTIES.CARRIER,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.ADDRESS,IP6.GATEWAY,IP6.DNS",
            &["device", "show"]
        ),
        query("TYPE,UUID,NAME", &["connection", "show"]),
        query("WIFI-HW,WIFI", &["general"])
    );
    Some(Box::new(parse(
        &devices?,
        &profiles?,
        &radio.unwrap_or_default(),
    )))
}

#[derive(Default)]
pub struct Network {
    data: Option<Box<Snapshot>>,
    loading: Option<Instant>,
    warning: Option<Profile>,
    problem: Option<&'static str>,
}

impl Network {
    pub fn new() -> Self {
        Self::default()
    }

    fn editor(&mut self, args: &[&str]) -> Task<Msg> {
        let result = Command::new("nm-connection-editor")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match result {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Task::done(Msg::Close)
            }
            Err(_) => {
                self.problem = Some("연결 편집기를 열지 못했습니다.");
                Task::none()
            }
        }
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Refresh if self.loading.is_none() => {
                self.warning = None;
                self.problem = None;
                let now = Instant::now();
                self.loading = Some(now);
                return Task::perform(snapshot(), move |data| Msg::Loaded(now, data));
            }
            Msg::Loaded(start, data) if self.loading == Some(start) => {
                self.loading = None;
                self.data = data;
                if self.data.is_none() {
                    self.problem = Some("NetworkManager에서 연결 정보를 읽을 수 없습니다.");
                }
            }
            Msg::Select(profile) => {
                self.warning = None;
                if let Some(data) = self.data.as_mut() {
                    let group = match profile.kind {
                        Kind::Wired => &mut data.wired,
                        Kind::Wifi => &mut data.wifi,
                    };
                    group.selected = group.profiles.iter().position(|p| p.uuid == profile.uuid);
                }
            }
            Msg::Create(kind) if self.loading.is_none() => {
                self.warning = None;
                return self.editor(&["--create", "--type", kind.setting()]);
            }
            Msg::Edit(kind) if self.loading.is_none() => {
                if let Some(p) = self.data.as_ref().and_then(|data| {
                    let g = data.group(kind);
                    g.profiles.get(g.selected?).cloned()
                }) {
                    if p.active || p.kind == Kind::Wired {
                        self.warning = Some(p);
                    } else {
                        return self.editor(&["--edit", &p.uuid]);
                    }
                }
            }
            Msg::Confirm => {
                if let Some(p) = self.warning.take() {
                    return self.editor(&["--edit", &p.uuid]);
                }
            }
            Msg::Cancel => self.warning = None,
            _ => {}
        }
        Task::none()
    }

    fn section<'a>(&'a self, data: &'a Snapshot, kind: Kind) -> Element<'a, Msg> {
        let group = data.group(kind);
        let (label, glyph) = match kind {
            Kind::Wifi => ("와이파이", "󰖩"),
            Kind::Wired => ("이더넷", "󰈀"),
        };
        let mut header = row![
            text(glyph)
                .font(Font::with_name("FiraCode Nerd Font Propo"))
                .size(19),
            text(label).size(17),
        ]
        .align_y(Alignment::Center)
        .spacing(8);
        if kind == Kind::Wifi {
            header = header.push(text(data.radio).size(13).width(Fill)).push(
                button(text("네트워크 선택").size(13))
                    .padding([6, 10])
                    .on_press_maybe((!group.devices.is_empty()).then_some(Msg::Wifi)),
            );
        }
        let mut content = column![header].spacing(8).width(Fill);
        if group.devices.is_empty() {
            content = content.push(text(format!("{label} 장치를 찾을 수 없습니다.")).size(14));
        }
        for d in &group.devices {
            let title = if d.connection.is_empty() {
                format!("{} · {}", d.name, d.state())
            } else {
                format!("{} · {} · {}", d.name, d.state(), d.connection)
            };
            content = content.push(
                text(title)
                    .size(14)
                    .width(Fill)
                    .wrapping(text::Wrapping::WordOrGlyph),
            );
            if d.state != 100 && d.addresses.is_empty() {
                continue;
            }
            for (caption, values) in [
                ("IP 주소", &d.addresses),
                ("게이트웨이", &d.gateways),
                ("DNS", &d.dns),
            ] {
                let value = if values.is_empty() {
                    "—".into()
                } else {
                    values.join("  ·  ")
                };
                content = content.push(row![
                    text(caption).size(13).width(78),
                    text(value)
                        .size(13)
                        .width(Fill)
                        .wrapping(text::Wrapping::WordOrGlyph),
                ]);
            }
        }
        if self.warning.as_ref().is_some_and(|p| p.kind == kind) {
            content = content
                .push(
                    text("연결 설정을 변경하고 저장하면 원격 접속이 끊길 수 있습니다.")
                        .size(14)
                        .style(text::danger),
                )
                .push(
                    row![
                        button(text("취소").size(14))
                            .on_press(Msg::Cancel)
                            .style(button::secondary),
                        button(text("편집기 열기").size(14)).on_press(Msg::Confirm),
                    ]
                    .spacing(8),
                );
        } else {
            let selected = group.selected.and_then(|i| group.profiles.get(i));
            let mut actions = row![].align_y(Alignment::Center).spacing(8);
            if selected.is_some() {
                actions = actions
                    .push(
                        pick_list(group.profiles.as_slice(), selected, Msg::Select)
                            .width(Fill)
                            .text_size(14)
                            .padding(7),
                    )
                    .push(
                        button(text("편집").size(14))
                            .style(button::secondary)
                            .padding([7, 10])
                            .on_press(Msg::Edit(kind)),
                    );
            } else {
                actions = actions.push(text("저장된 연결 없음").size(13).width(Fill));
            }
            content = content.push(
                actions.push(
                    button(text("추가").size(14))
                        .style(button::secondary)
                        .padding([7, 10])
                        .on_press(Msg::Create(kind)),
                ),
            );
        }
        container(content)
            .padding(12)
            .width(Fill)
            .style(container::rounded_box)
            .into()
    }

    // The settings panel owns the scrollable around this column.
    pub fn view(&self) -> Element<'_, Msg> {
        let mut content = column![].width(Fill).spacing(10);
        if self.loading.is_some() {
            return text("네트워크 상태를 확인하고 있습니다…").size(15).into();
        }
        if let Some(problem) = self.problem {
            content = content.push(text(problem).size(14).style(text::danger));
        }
        if let Some(data) = &self.data {
            content = content
                .push(self.section(data, Kind::Wifi))
                .push(self.section(data, Kind::Wired));
        }
        content
            .push(
                row![
                    text("프로필을 선택해도 연결은 바뀌지 않습니다.")
                        .size(13)
                        .width(Fill),
                    button(text("새로 고침").size(14))
                        .style(button::secondary)
                        .on_press(Msg::Refresh)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Network {
        let active = "11111111-2222-3333-4444-555555555555";
        let other = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let devices = format!(
            r"GENERAL.DEVICE:eth2
GENERAL.TYPE:ethernet
GENERAL.STATE:100 (connected)
GENERAL.CONNECTION:유선\: 1
GENERAL.CON-UUID:{active}
IP4.ADDRESS[1]:192.0.2.1/24
IP4.GATEWAY:192.0.2.254
IP4.DNS[1]:192.0.2.2
IP6.DNS[1]:2001\:db8\:\:53

GENERAL.DEVICE:lo
GENERAL.TYPE:loopback
IP4.ADDRESS[1]:127.0.0.1/8

GENERAL.DEVICE:wlan0
GENERAL.TYPE:wifi
GENERAL.STATE:30 (disconnected)"
        );
        let profiles = format!(
            r"802-3-ethernet:{other}:유선 2
802-3-ethernet:{active}:유선\: 1
802-11-wireless:invalid:skip"
        );
        Network {
            data: Some(Box::new(parse(&devices, &profiles, "enabled:enabled"))),
            ..Network::new()
        }
    }

    #[test]
    fn only_matching_device_data_and_no_implicit_edits() {
        let mut n = sample();
        let data = n.data.as_ref().unwrap();
        assert_eq!(data.wired.devices.len(), 1);
        assert_eq!(data.wired.devices[0].dns, ["192.0.2.2", "2001:db8::53"]);
        assert_eq!(data.wired.profiles[0].name, "유선: 1");
        assert!(data.wired.profiles[0].active);
        assert!(data.wifi.profiles.is_empty());
        assert!(data.wifi.devices[0].addresses.is_empty());
        let other = data.wired.profiles[1].clone();
        let _ = n.update(Msg::Edit(Kind::Wired));
        assert!(n.warning.as_ref().is_some_and(|p| p.active));
        let _ = n.update(Msg::Cancel);
        let _ = n.update(Msg::Select(other));
        assert!(n.warning.is_none());
        assert_eq!(n.data.unwrap().wired.selected, Some(1));
    }

    #[test]
    fn network_cards_fit_a_narrow_settings_panel() {
        use iced::advanced::{layout, widget::Tree};
        use iced::{Renderer, Size};
        fn check(node: &layout::Node) {
            for child in node.children() {
                let b = child.bounds();
                assert!(b.x + b.width <= node.size().width + 1.0);
                check(child);
            }
        }
        let renderer = Renderer::new(Font::with_name("Noto Sans CJK KR"), 16.0.into());
        let mut n = sample();
        for width in [470.0, 320.0] {
            for m in [Msg::Cancel, Msg::Edit(Kind::Wired)] {
                let _ = n.update(m);
                let mut view = n.view();
                let mut tree = Tree::new(view.as_widget());
                let limits = layout::Limits::new(Size::ZERO, Size::new(width, f32::INFINITY));
                let node = view.as_widget_mut().layout(&mut tree, &renderer, &limits);
                assert_eq!(node.size().width, width);
                check(&node);
            }
        }
    }
}
