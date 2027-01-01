use crate::{Message, ipc};
use iced::{
    Alignment, Color, Element, Fill, Task, Theme,
    theme::Palette,
    widget::{button, column, container, image as picture, row, scrollable, slider, space, text},
};
use image::{DynamicImage, imageops::FilterType};
use serde_json::{Value, json};
use std::path::PathBuf;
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
        [0x17261f, 0xd6e3d6, 0x8ad4a4],
        [0xeceee6, 0x33362f, 0x2f6b4f],
    ),
    (
        "jade",
        "옥",
        [0x13262b, 0xcfe3dc, 0x66d3dc],
        [0xe8f1f3, 0x22393f, 0x0b6675],
    ),
    (
        "plum",
        "자두",
        [0x2b1b2c, 0xe4dbe9, 0xf3a0cd],
        [0xf6edf4, 0x3a2840, 0x902e6a],
    ),
    (
        "clay",
        "감",
        [0x2a1f1a, 0xf0dfd3, 0xffab74],
        [0xf7efe8, 0x44342b, 0xa4470d],
    ),
];
fn color(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}
fn palette(i: usize, light: bool) -> [u32; 3] {
    let (_, _, dark, bright) = THEMES[i];
    if light { bright } else { dark }
}
#[derive(Debug, Clone)]
pub enum Msg {
    Palette(usize),
    Pick,
    Choose(String),
    Set(&'static str, f32),
    Apply,
    Ready(u64, Option<picture::Handle>),
    Fit(bool),
}
pub struct Style {
    pub theme: Theme,
    pub light: bool,
    index: usize,
    pub image: Option<picture::Handle>,
    wall: Value,
    revision: u64,
    error: bool,
}
impl Style {
    pub fn new() -> Self {
        let mut wall = ipc::read("wallpaper/settings.json");
        if !wall.is_object() {
            wall = json!({})
        }
        if !wall["now"].is_string() {
            let url = ipc::run(
                "gsettings",
                &["get", "org.gnome.desktop.background", "picture-uri-dark"],
            );
            wall["now"] = json!(url.trim_matches('\'').trim_start_matches("file://"))
        }
        let key = ipc::read("palette.json");
        let css =
            std::fs::read_to_string(ipc::config().join("theme/colors.css")).unwrap_or_default();
        let name = key
            .as_str()
            .or_else(|| css.split_whitespace().nth(1))
            .unwrap_or("sky");
        let index = THEMES.iter().position(|t| t.0 == name).unwrap_or(0);
        let light = !ipc::run(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
        )
        .contains("prefer-dark");
        let mut s = Self {
            theme: Theme::Dark,
            index,
            light,
            image: None,
            wall,
            revision: 0,
            error: false,
        };
        s.recolor(false);
        s
    }
    pub fn recolor(&mut self, save: bool) {
        let [bg, fg, accent] = palette(self.index, self.light);
        self.theme = Theme::custom(
            THEMES[self.index].0,
            Palette {
                background: color(bg),
                text: color(fg),
                primary: color(accent),
                ..if self.light {
                    Palette::LIGHT
                } else {
                    Palette::DARK
                }
            },
        );
        if !save {
            return;
        }
        let _ = ipc::store(
            "palette.json",
            json!(THEMES[self.index].0).to_string().as_bytes(),
        );
        let _=ipc::store("theme/colors.kdl",format!("layout {{\n    focus-ring {{\n        active-color \"#{accent:06x}\"\n        inactive-color \"#{fg:06x}44\"\n    }}\n}}\n").as_bytes());
        let _ = ipc::store(
            "theme/mako",
            format!(
                "background-color=#{bg:06x}f5\ntext-color=#{fg:06x}\nborder-color=#{accent:06x}\n"
            )
            .as_bytes(),
        );
        ipc::spawn("makoctl", &["reload"]);
    }
    fn path(&self) -> &str {
        self.wall["now"].as_str().unwrap_or("")
    }
    pub fn render(&mut self, width: u32, height: u32) -> Task<Message> {
        self.revision += 1;
        let rev = self.revision;
        let path = self.path().to_string();
        let opts = self.wall["looks"][&path].clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || render(&path, &opts, width, height))
                    .await
                    .ok()
                    .flatten()
            },
            move |handle| Message::Style(Msg::Ready(rev, handle)),
        )
    }
    pub fn update(&mut self, msg: Msg, size: (u32, u32)) -> Task<Message> {
        match msg {
            Msg::Palette(i) => {
                self.index = i;
                self.recolor(true)
            }
            Msg::Pick => {
                return Task::perform(
                    async {
                        tokio::process::Command::new("zenity")
                            .args([
                                "--file-selection",
                                "--title=배경화면",
                                "--file-filter=그림 | *.jpg *.jpeg *.png *.webp *.JPG *.PNG",
                            ])
                            .output()
                            .await
                            .ok()
                            .filter(|o| o.status.success())
                            .map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string())
                            .unwrap_or_default()
                    },
                    |p| Message::Style(Msg::Choose(p)),
                );
            }
            Msg::Choose(p) if !p.is_empty() => {
                self.wall["now"] = json!(p);
                return self.render(size.0, size.1);
            }
            Msg::Set(key, v) => {
                let p = self.path().to_owned();
                self.wall["looks"][p][key] = json!(v)
            }
            Msg::Fit(v) => {
                let p = self.path().to_owned();
                self.wall["looks"][p]["fit"] = json!(v);
                return self.render(size.0, size.1);
            }
            Msg::Apply => return self.render(size.0, size.1),
            Msg::Ready(rev, handle) if rev == self.revision => {
                self.error =
                    handle.is_none() && !self.path().is_empty() && !self.path().starts_with('#');
                if !self.error {
                    self.image = handle;
                    if rev > 1 {
                        self.error =
                            ipc::store("wallpaper/settings.json", self.wall.to_string().as_bytes())
                                .is_err();
                    }
                }
            }
            _ => {}
        }
        Task::none()
    }
    pub fn background(&self) -> Element<'_, Message> {
        let area: Element<_> = if let Some(h) = &self.image {
            picture(h.clone())
                .width(Fill)
                .height(Fill)
                .content_fit(iced::ContentFit::Contain)
                .into()
        } else {
            space().into()
        };
        let c = solid(self.path()).unwrap_or(self.theme.palette().background);
        iced::widget::mouse_area(
            container(area)
                .center(Fill)
                .style(move |_| container::Style::default().background(c)),
        )
        .on_right_press(Message::Command("wallpaper".into()))
        .on_press(Message::Close)
        .into()
    }
    pub fn editor(&self) -> Element<'_, Message> {
        let options = &self.wall["looks"][self.path()];
        let mut content = column![
            row![
                text("배경화면과 테마").size(22),
                space::horizontal(),
                button("×").on_press(Message::Close).style(button::text)
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(15);
        let choices = THEMES.iter().enumerate().map(|(i, (_, name, _, _))| {
            let accent = color(palette(i, self.light)[2]);
            let selected = self.index == i;
            button(text(*name).size(15).center().width(Fill))
                .style(move |t: &Theme, _| button::Style {
                    background: Some(accent.into()),
                    text_color: if t.extended_palette().is_dark {
                        Color::BLACK
                    } else {
                        Color::WHITE
                    },
                    border: iced::border::rounded(10)
                        .width(if selected { 2 } else { 0 })
                        .color(t.palette().text),
                    ..Default::default()
                })
                .padding(10)
                .width(Fill)
                .on_press(Message::Style(Msg::Palette(i)))
                .into()
        });
        content = content.push(row(choices).spacing(8));
        if let Some(h) = &self.image {
            content = content.push(container(picture(h.clone()).height(128)).center_x(Fill))
        }
        if self.error {
            content = content.push(text("그림을 불러오거나 저장하지 못했습니다."))
        }
        let fit = options["fit"].as_bool().unwrap_or(false);
        content = content.push(
            row![
                button("사진 고르기").on_press(Message::Style(Msg::Pick)),
                button(if fit {
                    "화면 채우기"
                } else {
                    "전체 사진 보기"
                })
                .style(button::secondary)
                .on_press(Message::Style(Msg::Fit(!fit)))
            ]
            .spacing(10),
        );
        for (key, label, min, max, init) in [
            ("zoom", "확대", 1., 4., 1.),
            ("x", "가로 위치", 0., 1., 0.5),
            ("y", "세로 위치", 0., 1., 0.5),
            ("light", "밝기", 0.3, 2., 1.),
            ("blur", "흐림", 0., 1., 0.),
            ("colour", "채도", 0., 2., 1.),
        ] {
            let val = options[key].as_f64().unwrap_or(init) as f32;
            content = content.push(
                row![
                    text(label).width(86),
                    slider(min..=max, val, move |v| Message::Style(Msg::Set(key, v)))
                        .step(0.01_f32)
                        .on_release(Message::Style(Msg::Apply)),
                    text(format!("{:.0}%", val * 100.)).width(58)
                ]
                .spacing(12),
            )
        }
        scrollable(content.padding(6)).into()
    }
}
fn solid(path: &str) -> Option<Color> {
    u32::from_str_radix(path.strip_prefix('#')?, 16)
        .ok()
        .map(color)
}
fn render(path: &str, opts: &Value, width: u32, height: u32) -> Option<picture::Handle> {
    let path = PathBuf::from(path);
    if !path.is_file() {
        return None;
    }
    let src = image::open(path).ok()?;
    let get = |k: &str, default: f32| opts[k].as_f64().map(|v| v as f32).unwrap_or(default);
    let (w, h) = (src.width() as f32, src.height() as f32);
    let (sx, sy) = (width as f32 / w, height as f32 / h);
    let fit = opts["fit"].as_bool().unwrap_or(false);
    let scale = if fit { sx.min(sy) } else { sx.max(sy) } * get("zoom", 1.).clamp(1., 4.);
    let (cw, ch) = (
        (width as f32 / scale).clamp(1., w),
        (height as f32 / scale).clamp(1., h),
    );
    let crop = src.crop_imm(
        ((w - cw) * get("x", 0.5).clamp(0., 1.)) as u32,
        ((h - ch) * get("y", 0.5).clamp(0., 1.)) as u32,
        cw.round() as u32,
        ch.round() as u32,
    );
    let blur = get("blur", 0.).clamp(0., 1.);
    let cap = if blur > 0.02 { 850 } else { 3200 };
    let mut img = crop
        .resize(width.min(cap), height.min(cap), FilterType::Triangle)
        .into_rgba8();
    let sat = get("colour", 1.).clamp(0., 2.);
    let light = get("light", 1.).clamp(0.2, 2.);
    for p in img.pixels_mut() {
        let l = p[0] as f32 * 0.299 + p[1] as f32 * 0.587 + p[2] as f32 * 0.114;
        for c in &mut p.0[0..3] {
            *c = ((l + (*c as f32 - l) * sat) * light) as u8
        }
    }
    if blur > 0.01 {
        img = DynamicImage::ImageRgba8(img)
            .fast_blur(blur * 22.)
            .into_rgba8()
    }
    Some(picture::Handle::from_rgba(
        img.width(),
        img.height(),
        img.into_raw(),
    ))
}
