//! Read-only NetworkManager snapshots. Profile changes require an explicit
//! action in the connection editor. Quick connect is owned by Control.
use crate::{
    settings::{quiet, ringed, tool},
    ui::{self, g},
};
use iced::widget::{button, column, container, row, text};
use iced::{Alignment::Center, Element, Fill, Padding, Task};
use std::{
    fmt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub enum Msg {
    Refresh,
    Loaded(Instant, Option<Box<Snapshot>>),
    Edit(Profile),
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
}

#[derive(Clone, Default)]
pub struct Snapshot {
    wifi: Group,
    wired: Group,
    /// Why Wi-Fi is off, or nothing.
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

/// Counts what the keyboard can reach while the page is being built.
struct Stops {
    next: usize,
    focus: Option<usize>,
}
impl Stops {
    fn here(&mut self) -> bool {
        self.next += 1;
        self.focus == Some(self.next - 1)
    }
}

impl Network {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn busy(&self) -> bool {
        self.loading.is_some()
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
                    self.problem = Some("네트워크 정보를 읽지 못했습니다");
                }
            }
            Msg::Create(kind) if self.loading.is_none() => {
                self.warning = None;
                return self.editor(&["--create", "--type", kind.setting()]);
            }
            // Saving a connection in use restarts it, and a wired one may carry this session.
            Msg::Edit(p) if self.loading.is_none() => {
                if p.active || p.kind == Kind::Wired {
                    self.warning = Some(p);
                } else {
                    return self.editor(&["--edit", &p.uuid]);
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

    /// What the keyboard can press, in the order `view` shows it.
    pub fn stops(&self) -> Vec<Msg> {
        let mut stops = vec![];
        for kind in self.data.iter().flat_map(|_| [Kind::Wifi, Kind::Wired]) {
            let group = self.data.as_ref().unwrap().group(kind);
            if kind == Kind::Wifi && !group.devices.is_empty() {
                stops.push(Msg::Wifi);
            }
            stops.push(Msg::Create(kind));
            for profile in &group.profiles {
                stops.push(Msg::Edit(profile.clone()));
                if self.warning.as_ref() == Some(profile) {
                    stops.extend([Msg::Cancel, Msg::Confirm]);
                }
            }
        }
        stops
    }

    fn section<'a>(
        &'a self,
        data: &'a Snapshot,
        kind: Kind,
        stops: &mut Stops,
    ) -> Element<'a, Msg> {
        let group = data.group(kind);
        let label = match kind {
            Kind::Wifi => "와이파이",
            Kind::Wired => "유선",
        };
        let ready = self.loading.is_none();
        let mut head = row![container(ui::heading(label)).width(Fill)].align_y(Center);
        if kind == Kind::Wifi && !group.devices.is_empty() {
            let focused = stops.here();
            head = head.push(tool(g::WIFI, "주변 네트워크", Some(Msg::Wifi), focused));
        }
        let focused = stops.here();
        head = head.push(tool(
            g::ADD,
            "연결 추가",
            ready.then_some(Msg::Create(kind)),
            focused,
        ));

        let mut rows: Vec<Element<_>> = vec![];
        if group.devices.is_empty() {
            rows.push(container(quiet("장치가 없습니다")).padding([2, 10]).into());
        }
        let off = match kind {
            Kind::Wifi => data.radio,
            Kind::Wired => "",
        };
        rows.extend(group.devices.iter().map(|d| device(d, kind, off)));
        for profile in &group.profiles {
            let pencil = ui::icon("\u{f0cb6}", 16.).style(ui::dim);
            let current = profile
                .active
                .then(|| ui::icon(g::CHECK, 16.).width(24).style(ui::accent));
            let focused = stops.here();
            let line = button(
                row![
                    container(current).width(24),
                    text(&profile.name)
                        .size(14)
                        .width(Fill)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    pencil
                ]
                .spacing(10)
                .align_y(Center),
            )
            .width(Fill)
            .padding([9, 10])
            .style(ringed(ui::ghost, focused))
            .on_press_maybe(ready.then(|| Msg::Edit(profile.clone())));
            let mut item = column![line].spacing(8).width(Fill).padding(4);
            if self.warning.as_ref() == Some(profile) {
                let cancel = stops.here();
                let confirm = stops.here();
                item = item.push(
                    row![
                        ui::prose("저장하면 원격 접속이 끊길 수 있습니다")
                            .size(13)
                            .width(Fill)
                            .style(ui::warn),
                        ui::push("취소", Some(Msg::Cancel)).style(ringed(ui::ghost, cancel)),
                        ui::push("그래도 편집", Some(Msg::Confirm))
                            .style(ringed(ui::soft, confirm)),
                    ]
                    .spacing(6)
                    .align_y(Center)
                    .padding(Padding::from([0, 6]).bottom(6).left(44)),
                );
            }
            rows.push(item.into());
        }
        if group.profiles.is_empty() {
            rows.push(
                container(quiet("저장된 연결이 없습니다"))
                    .padding([0, 10])
                    .into(),
            );
        }
        column![container(head).padding([0, 4]), ui::group(rows)]
            .spacing(3)
            .into()
    }

    /// The settings panel owns the scrollable around this column.
    pub fn view(&self, focus: Option<usize>) -> Element<'_, Msg> {
        let mut content = column![].width(Fill).spacing(14);
        if let Some(problem) = self.problem {
            content = content
                .push(container(ui::prose(problem).size(13.5).style(ui::bad)).padding([10, 4]));
        }
        match &self.data {
            Some(data) => {
                let mut stops = Stops { next: 0, focus };
                for kind in [Kind::Wifi, Kind::Wired] {
                    content = content.push(self.section(data, kind, &mut stops));
                }
                debug_assert_eq!(stops.next, self.stops().len());
            }
            None if self.busy() => content = content.push(quiet("네트워크를 확인하는 중…")),
            None => {}
        }
        content.into()
    }
}

/// State and name in one row, then its addresses in quiet ones.
fn device<'a>(d: &'a Device, kind: Kind, off: &'static str) -> Element<'a, Msg> {
    let on = d.state == 100;
    let glyph = match (kind, on) {
        (Kind::Wifi, true) => g::WIFI,
        (Kind::Wifi, false) => g::WIFI_OFF,
        (Kind::Wired, _) => g::ETHERNET,
    };
    let glyph = ui::icon(glyph, 18.).width(24);
    let (name, adapter) = match d.connection.as_str() {
        "" => (&d.name, None),
        _ => (
            &d.connection,
            Some(text(&d.name).size(12.5).style(ui::faint)),
        ),
    };
    let state = if on || off.is_empty() { d.state() } else { off };
    let mut body = column![
        row![
            if on {
                glyph.style(ui::accent)
            } else {
                glyph.style(ui::faint)
            },
            row![
                text(name)
                    .size(14.5)
                    .font(ui::MEDIUM)
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .style(ui::strong),
                adapter
            ]
            .spacing(8)
            .align_y(Center)
            .width(Fill),
            text(state).size(13).style(ui::dim)
        ]
        .spacing(10)
        .align_y(Center)
    ]
    .spacing(6);
    for (caption, values) in [
        ("IP 주소", &d.addresses),
        ("게이트웨이", &d.gateways),
        ("DNS", &d.dns),
    ] {
        if values.is_empty() {
            continue;
        }
        let values = column(values.iter().map(|value| {
            text(value)
                .size(13)
                .wrapping(text::Wrapping::WordOrGlyph)
                .into()
        }))
        .spacing(2)
        .width(Fill);
        body = body.push(
            row![text(caption).size(12.5).width(74).style(ui::dim), values]
                .padding(Padding::ZERO.left(34)),
        );
    }
    container(body).width(Fill).padding([15, 14]).into()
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
        let [active, other] = [0, 1].map(|i| data.wired.profiles[i].clone());
        // Wired connections may carry the remote session, in use or not.
        for profile in [active, other] {
            let _ = n.update(Msg::Edit(profile.clone()));
            assert!(n.warning.as_ref() == Some(&profile));
            let _ = n.update(Msg::Cancel);
            assert!(n.warning.is_none());
        }
    }

    #[test]
    fn the_keyboard_reaches_the_answers_right_after_their_connection() {
        let mut n = sample();
        let plain = n.stops();
        assert!(matches!(
            plain[..],
            [
                Msg::Wifi,
                Msg::Create(Kind::Wifi),
                Msg::Create(Kind::Wired),
                Msg::Edit(_),
                Msg::Edit(_)
            ]
        ));
        let _ = n.update(plain[3].clone());
        assert!(matches!(
            n.stops()[3..6],
            [Msg::Edit(_), Msg::Cancel, Msg::Confirm]
        ));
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
        let renderer = Renderer::new(ui::SANS, 15.0.into());
        let mut n = sample();
        for width in [470.0, 320.0] {
            let profile = n.data.as_ref().unwrap().wired.profiles[0].clone();
            for m in [Msg::Cancel, Msg::Edit(profile)] {
                let _ = n.update(m);
                let mut view = n.view(None);
                let mut tree = Tree::new(view.as_widget());
                let limits = layout::Limits::new(Size::ZERO, Size::new(width, f32::INFINITY));
                let node = view.as_widget_mut().layout(&mut tree, &renderer, &limits);
                assert_eq!(node.size().width, width);
                check(&node);
            }
        }
    }
}
