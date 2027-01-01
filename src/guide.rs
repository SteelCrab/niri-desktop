//! Shortcut guide. Its previews are drawn: no real window is moved and no screen is read.
use crate::{
    Message,
    ui::{self, Tone, g, mix},
};
use iced::{
    Alignment::Center,
    Color, Element, Fill, Font, Padding, Point, Rectangle, Renderer, Size, Task, Theme, Vector,
    font::Weight,
    keyboard::key::Named,
    mouse,
    widget::{
        button, canvas,
        canvas::{Frame, Geometry, Path},
        column, container, mouse_area, operation, row, space, text, tooltip,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Demo {
    Overview,
    Search,
    Controls,
    Terminal,
    Overlay,
    Close,
    Region,
    Lock,
    Quit,
    Focus,
    Vertical,
    Move,
    Max,
    Full,
    Width,
    Resize,
    Stack,
    Tabs,
    Float,
    Workspace,
    Send,
    Monitor,
    Menu,
    Screen,
    Window,
}
/// What it does, its keys, and the spare keys for when the Mac keeps ⌘ to itself.
type Shortcut = (Demo, &'static str, &'static str, &'static str);
// The slash that is a key is the full-width one: a plain slash separates alternatives.
const GROUPS: [(&str, &[Shortcut]); 4] = [
    (
        "자주 쓰는 단축키",
        &[
            (Demo::Overview, "전체 창 한눈에 보기", "⌘ 누르고 떼기", ""),
            (Demo::Search, "앱 검색", "⌘ D", "⌃ ⌥ D"),
            (Demo::Controls, "제어센터", "⌘ ⇧ C", ""),
            (Demo::Terminal, "터미널", "⌘ T", "⌃ ⌥ T"),
            (Demo::Overlay, "기본 단축키 목록", "⌘ ⇧ ／", "⌃ ⌥ K"),
            (Demo::Close, "창 닫기", "⌘ Q", "⌃ ⌥ W"),
            (Demo::Lock, "화면 잠금", "⌘ ⌥ L", ""),
            (Demo::Quit, "로그아웃 확인", "⌘ ⇧ E", "⌃ ⌥ Q"),
        ],
    ),
    (
        "화면 캡처",
        &[
            (Demo::Menu, "캡처 메뉴", "⌃ ⌥ S", ""),
            (Demo::Region, "영역 캡처", "PrtSc", ""),
            (Demo::Window, "현재 창 캡처", "⌥ PrtSc", ""),
            (Demo::Screen, "화면 전체 캡처", "⌃ PrtSc", ""),
        ],
    ),
    (
        "창 관리",
        &[
            (Demo::Focus, "옆 열로 이동", "⌘ ← / →", ""),
            (Demo::Vertical, "위아래 창으로 이동", "⌘ ↑ / ↓", ""),
            (Demo::Move, "열 또는 창 옮기기", "⌘ ⌃ 방향키", ""),
            (Demo::Max, "열 너비 최대화", "⌘ F", ""),
            (Demo::Full, "전체 화면", "⌘ ⇧ F", "⌃ ⌥ F"),
            (Demo::Width, "너비 전환", "⌘ R", ""),
            (Demo::Resize, "너비 줄이기, 늘리기", "⌘ − / =", ""),
            (Demo::Stack, "옆 열에 합치기, 빼기", "⌘ [ / ]", ""),
            (Demo::Tabs, "탭으로 보기", "⌘ W", ""),
            (Demo::Float, "창 띄우기, 되돌리기", "⌘ V", ""),
        ],
    ),
    (
        "작업공간과 모니터",
        &[
            (Demo::Workspace, "번호로 이동", "⌘ 1–9", ""),
            (Demo::Send, "다른 작업공간으로 보내기", "⌘ ⌃ 1–9", ""),
            (Demo::Workspace, "아래, 위로 이동", "⌘ U / I", ""),
            (Demo::Send, "아래, 위로 보내기", "⌘ ⌃ U / I", ""),
            (Demo::Monitor, "다른 모니터로 이동", "⌘ ⇧ 방향키", ""),
        ],
    ),
];
const LIST: &str = "guide-list";
const ROW: f32 = 38.;
const HEAD: f32 = 34.;
/// A preview plays twice and then keeps its last picture.
const LOOP: f32 = 1.9;
pub const PLAY: f32 = LOOP * 2.;

fn shortcuts() -> impl Iterator<Item = &'static Shortcut> {
    GROUPS.iter().flat_map(|(_, keys)| keys.iter())
}

/// The short still at the start of each round shows how things were before.
fn progress(seconds: f32) -> f32 {
    if seconds >= PLAY {
        return 1.;
    }
    let t = ((seconds % LOOP - 0.24) / 0.78).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Where the keyboard goes from here, and what it takes to bring that row into view.
pub fn key(now: usize, key: Named, shift: bool) -> Option<(usize, Task<Message>)> {
    let last = shortcuts().count() - 1;
    let next = match key {
        Named::ArrowDown => (now + 1).min(last),
        Named::ArrowUp => now.saturating_sub(1),
        Named::Tab if shift => now.saturating_sub(1),
        Named::Tab => (now + 1).min(last),
        Named::PageDown => (now + 8).min(last),
        Named::PageUp => now.saturating_sub(8),
        Named::Home => 0,
        Named::End => last,
        Named::Enter | Named::Space => now,
        _ => return None,
    };
    // The row stays near the middle of the part in view, about 480 high.
    let y = (depth(next) + HEAD - 220.) / (depth(last) + HEAD + ROW - 480.);
    let offset = iced::widget::scrollable::RelativeOffset {
        x: 0.,
        y: y.clamp(0., 1.),
    };
    Some((next, operation::snap_to(LIST, offset)))
}
/// Distance between a row and the first one.
fn depth(index: usize) -> f32 {
    let mut first = 0;
    let heads = GROUPS
        .iter()
        .take_while(|(_, keys)| {
            first += keys.len();
            first - keys.len() <= index
        })
        .count();
    index as f32 * ROW + (heads - 1) as f32 * HEAD
}

/// `seconds` since this shortcut was chosen.
pub fn view(chosen: usize, seconds: f32) -> Element<'static, Message> {
    let mut list = column![];
    let mut i = 0;
    for (group, keys) in GROUPS {
        list = list.push(
            container(ui::heading(group))
                .height(HEAD)
                .align_bottom(HEAD)
                .padding(Padding::ZERO.left(10).bottom(5)),
        );
        for (_, name, keys, _) in keys {
            let line = button(
                row![text(*name).size(14).width(Fill), ui::keycaps(keys)]
                    .align_y(Center)
                    .height(Fill),
            )
            .width(Fill)
            .height(ROW)
            .padding([0, 10])
            .style(ui::pick(chosen == i))
            .on_press(Message::Hover(i));
            list = list.push(mouse_area(line).on_enter(Message::Hover(i)));
            i += 1;
        }
    }
    let (demo, name, keys, spare) = *shortcuts().nth(chosen).unwrap_or(&GROUPS[0].1[0]);
    let spare = (!spare.is_empty()).then(|| {
        row![
            text("원격 접속 예비 키")
                .size(13)
                .width(Fill)
                .style(ui::dim),
            ui::keycaps(spare)
        ]
        .align_y(Center)
    });
    let sample = container(
        column![
            canvas(Preview(demo, progress(seconds)))
                .width(Fill)
                .height(SAMPLE * 210. / 360.),
            column![
                row![
                    text(name)
                        .size(16)
                        .font(ui::MEDIUM)
                        .width(Fill)
                        .style(ui::strong),
                    ui::keycaps(keys)
                ]
                .align_y(Center),
                spare
            ]
            .spacing(10)
            .padding(Padding::from([0, 6]).bottom(6))
        ]
        .spacing(14),
    )
    .width(SAMPLE + 20.)
    .padding(10)
    .style(ui::well);
    let legend = row(
        [("⌘", "Super"), ("⇧", "Shift"), ("⌃", "Ctrl"), ("⌥", "Alt")].map(|(cap, name)| {
            row![ui::keycaps(cap), text(name).size(12.5).style(ui::dim)]
                .spacing(6)
                .align_y(Center)
                .into()
        }),
    )
    .spacing(18);
    column![
        row![
            ui::title("단축키").width(Fill),
            ui::tip(
                ui::close(Message::Close),
                "닫기 (Esc)",
                tooltip::Position::Bottom
            )
        ]
        .align_y(Center),
        row![
            ui::scrolling(list).id(LIST).width(Fill).height(Fill),
            column![
                sample,
                space().height(Fill),
                container(legend).center_x(Fill)
            ]
            .width(SAMPLE + 20.)
            .height(Fill)
        ]
        .spacing(20)
    ]
    .spacing(10)
    .into()
}
const SAMPLE: f32 = 404.;

// ---- previews ---------------------------------------------------------------
#[derive(Clone, Copy)]
enum Kind {
    Files,
    Terminal,
    Web,
}

struct Preview(Demo, f32);
impl canvas::Program<Message> for Preview {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        frame.scale(bounds.width / 360.);
        let mut scene = Scene {
            frame,
            tone: Tone::of(theme),
        };
        scene.play(self.0, self.1);
        vec![scene.frame.into_geometry()]
    }
}

/// A miniature desktop of 360 by 210.
struct Scene {
    frame: Frame,
    tone: Tone,
}
impl Scene {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, radius: f32) {
        if w <= 0. || h <= 0. || color.a <= 0. {
            return;
        }
        let shape = Path::rounded_rectangle(
            Point::new(x, y),
            Size::new(w, h),
            radius.min(w / 2.).min(h / 2.).into(),
        );
        self.frame.fill(&shape, color);
    }
    fn glyph(&mut self, glyph: &str, x: f32, y: f32, size: f32, color: Color) {
        self.words(glyph, ui::ICON, x, y, size, color);
    }
    fn words(&mut self, words: &str, font: Font, x: f32, y: f32, size: f32, color: Color) {
        self.frame.fill_text(canvas::Text {
            content: words.into(),
            position: Point::new(x, y),
            color,
            size: size.into(),
            line_height: text::LineHeight::Relative(1.),
            font,
            align_x: text::Alignment::Center,
            align_y: iced::alignment::Vertical::Center,
            ..canvas::Text::default()
        });
    }
    /// A window whose border turns to the accent as it takes the focus.
    fn window(&mut self, x: f32, y: f32, w: f32, h: f32, kind: Kind, focus: f32) {
        if w.min(h) < 8. {
            return;
        }
        let t = self.tone;
        let mark = mix(t.bg, t.accent, 0.75);
        self.rect(x, y, w, h, mix(t.line, t.accent, focus), 7.);
        self.rect(x + 2., y + 2., w - 4., h - 4., t.bg, 5.5);
        // Drawn for 168 by 158. Dots stay round whatever shape the window takes.
        let (wide, high) = (w / 168., h / 158.);
        let even = wide.min(high);
        let mut part = |px: f32, py: f32, pw: f32, ph: f32, color, radius: f32| {
            let (fw, fh) = if pw == ph {
                (pw * even, ph * even)
            } else {
                (pw * wide, ph * high)
            };
            let (left, top) = ((px + pw / 2.) * wide, (py + ph / 2.) * high);
            self.rect(
                x + left - fw / 2.,
                y + top - fh / 2.,
                fw,
                fh,
                color,
                radius * even,
            );
        };
        for i in 0..3 {
            part(10. + 8. * i as f32, 9., 5., 5., t.faint, 2.5);
        }
        part(46., 8., 98., 6., t.track, 3.);
        match kind {
            Kind::Files => {
                part(8., 21., 38., 129., t.well, 4.);
                for i in 0..5 {
                    let color = if i == 0 { mark } else { t.line };
                    part(13., 32. + 15. * i as f32, 26., 5., color, 2.5);
                }
                for i in 0..6 {
                    let (a, b) = (56. + 36. * (i % 3) as f32, 36. + 49. * (i / 3) as f32);
                    part(a, b - 3., 12., 8., mark, 2.);
                    part(a, b, 26., 19., mark, 3.);
                    part(a + 2., b + 25., 22., 4., t.line, 2.);
                }
            }
            Kind::Terminal => {
                part(7., 20., 154., 130., t.field, 4.);
                for (i, length) in [80., 136., 116., 42.].into_iter().enumerate() {
                    let color = if i == 0 { mark } else { t.faint };
                    part(14., 32. + 12. * i as f32, length, 4., color, 2.);
                }
                part(14., 84., 6., 10., mark, 1.);
            }
            Kind::Web => {
                part(10., 22., 148., 59., t.chosen, 5.);
                part(113., 33., 19., 19., mark, 9.5);
                part(13., 91., 95., 8., t.dim, 4.);
                for (i, length) in [138., 126., 97.].into_iter().enumerate() {
                    part(13., 109. + 11. * i as f32, length, 5., t.line, 2.5);
                }
            }
        }
    }
    fn veil(&mut self, share: f32) {
        let color = if self.tone.light {
            Color::from_rgb8(40, 44, 50)
        } else {
            self.tone.field
        };
        self.rect(0., 0., 360., 210., color.scale_alpha(share), 8.);
    }
    /// The edge of what a screenshot will hold.
    fn outline(&mut self, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
        let edge = canvas::Stroke::default()
            .with_color(self.tone.accent.scale_alpha(alpha))
            .with_width(2.5);
        let shape = Path::rounded_rectangle(Point::new(x, y), Size::new(w, h), 7.into());
        self.frame.stroke(&shape, edge);
    }
    fn shutter(&mut self, x: f32, y: f32, t: f32) {
        let size = 40. * (0.7 + 0.3 * t);
        let tone = self.tone;
        self.rect(
            x - size / 2.,
            y - size / 2.,
            size,
            size,
            tone.accent.scale_alpha(t),
            size,
        );
        self.glyph(g::CAMERA, x, y, size * 0.5, tone.on.scale_alpha(t));
    }

    fn play(&mut self, demo: Demo, t: f32) {
        use Demo as D;
        let tone = self.tone;
        self.rect(0., 0., 360., 210., tone.track, 8.);
        let windows = |s: &mut Self| s.windows(demo, t);
        // Full screen covers the bar and the dock; everything else stays below them.
        if demo != D::Full {
            windows(self);
            // What slides away upwards disappears at the edge of the screen.
            self.rect(0., 0., 360., 12., tone.track, 8.);
        }
        let marker = if matches!(demo, D::Workspace | D::Send) {
            14. * t
        } else {
            0.
        };
        self.rect(6., 5., 348., 14., tone.bg, 5.);
        for i in 0..2 {
            self.rect(11. + 14. * i as f32, 8., 9., 8., tone.chosen, 3.);
        }
        self.rect(11. + marker, 8., 9., 8., tone.accent, 3.);
        for i in 0..4 {
            self.rect(299. + 14. * i as f32, 9., 6., 6., tone.dim, 3.);
        }
        self.rect(94., 188., 172., 17., tone.bg, 6.);
        self.rect(99., 192., 97., 9., tone.track, 4.);
        for i in 0..4 {
            let color = if i == 0 { tone.accent } else { tone.faint };
            self.rect(204. + 15. * i as f32, 192., 9., 9., color, 3.);
        }
        if demo == D::Full {
            windows(self);
        }
        self.over(demo, t);
    }

    fn windows(&mut self, demo: Demo, t: f32) {
        use Demo as D;
        use Kind::{Files, Terminal, Web};
        match demo {
            D::Overview => {
                self.frame.push_transform();
                self.frame.translate(Vector::new(68. * t, 40. * t));
                self.frame.scale(1. - 0.38 * t);
                self.window(8., 25. - 171. * t, 344., 157., Terminal, 0.);
                self.window(8., 196., 344., 157., Files, 0.);
                self.window(8., 25., 168., 157., Files, 1.);
                self.window(184., 25., 168., 157., Web, 0.);
                self.frame.pop_transform();
                return;
            }
            D::Vertical => {
                self.window(8., 25., 168., 157., Files, 0.);
                self.window(184., 25., 168., 75., Web, 1. - t);
                self.window(184., 107., 168., 75., Terminal, t);
                return;
            }
            D::Tabs => {
                self.window(8., 25., 168., 157., Files, 0.);
                self.window(184., 107. + 66. * t, 168., 75. * (1. - t), Terminal, 0.);
                self.window(184., 25. + 13. * t, 168., 75. + 69. * t, Web, 1.);
                self.rect(185., 25., 80., 9. * t, self.tone.accent, 3.);
                self.rect(270., 25., 80., 9. * t, self.tone.faint, 3.);
                return;
            }
            D::Monitor => {
                for x in [5., 187.] {
                    self.rect(x, 46., 168., 110., self.tone.faint, 8.);
                    self.rect(x + 2., 48., 164., 106., self.tone.well, 6.);
                }
                self.window(11., 52., 156., 98., Files, 1. - t);
                self.window(193., 52., 156., 98., Web, t);
                return;
            }
            _ => {}
        }
        let (mut x, mut y, mut w, mut h, mut other) = (8., 25., 168., 157., 184.);
        // niri keeps every other window as wide as it was and scrolls the row instead.
        let wider = match demo {
            D::Width => 60.,
            D::Resize => 34.,
            D::Max => 176.,
            D::Full => 192.,
            D::Close => -176.,
            _ => 0.,
        } * t;
        w += wider;
        other += wider;
        let (mut top, mut tall, mut focus) = (25., 157., 0.);
        match demo {
            D::Full => (x, y, h) = (8. * (1. - t), 25. * (1. - t), 157. + 53. * t),
            D::Move => (x, other) = (x + 176. * t, other - 176. * t),
            D::Float => {
                (x, y, w, h) = (8. + 94. * t, 25. + 25. * t, 168. - 16. * t, 157. - 50. * t)
            }
            D::Workspace => {
                (y, top) = (y - 168. * t, top - 168. * t);
                self.window(8., 193. - 168. * t, 344., 157., Terminal, t);
            }
            D::Send => (y, other) = (y + 185. * t, other - 176. * t),
            D::Stack => {
                (x, h) = (x + 176. * t, h - 82. * t);
                (top, tall) = (25. + 82. * t, h);
            }
            D::Focus => focus = t,
            _ => {}
        }
        self.window(other, top, 168., tall, Web, focus);
        let new = if demo == D::Terminal { t } else { 0. };
        self.window(x, y, w, h, Files, 1. - focus.max(new));
        if demo == D::Terminal {
            self.window(360. - 176. * t, 25., 168., 157., Terminal, 1.);
        }
    }

    /// Panels, questions and capture marks, above the desktop.
    fn over(&mut self, demo: Demo, t: f32) {
        use Demo as D;
        let tone = self.tone;
        let faded = |color: Color| color.scale_alpha(t);
        match demo {
            D::Controls => {
                let x = 360. - 122. * t;
                self.rect(x - 1., 23., 118., 129., tone.line, 10.);
                self.rect(x, 24., 116., 127., tone.bg, 9.);
                for i in 0..4 {
                    let color = if i == 1 { tone.accent } else { tone.chosen };
                    self.rect(x + 10. + 25. * i as f32, 35., 18., 18., color, 9.);
                }
                for i in 0..3 {
                    let y = 67. + 22. * i as f32;
                    self.rect(x + 9., y, 98., 6., tone.track, 3.);
                    self.rect(x + 9., y, 70. - 14. * i as f32, 6., tone.accent, 3.);
                }
            }
            D::Search => {
                let y = 187. - 94. * t;
                self.rect(93., y - 1., 174., 19. + 95. * t, faded(tone.line), 7.);
                self.rect(94., y, 172., 17. + 95. * t, faded(tone.bg), 6.);
                for i in 0..4 {
                    let y = y + 8. + 25. * i as f32;
                    let color = if i == 0 { tone.accent } else { tone.chosen };
                    self.rect(102., y, 12., 12., faded(color), 3.);
                    let length = 110. - 32. * (i % 2) as f32;
                    self.rect(122., y + 4., length, 5., faded(tone.faint), 2.5);
                }
            }
            D::Lock => {
                let ground = mix(tone.bg, tone.text, 0.03);
                self.rect(0., 0., 360., 210., ground.scale_alpha(0.97 * t), 8.);
                self.rect(157., 43., 46., 4., faded(tone.dim), 2.);
                let thin = Font {
                    weight: Weight::Light,
                    ..ui::SANS
                };
                self.words("12:30", thin, 180., 70., 38., faded(tone.text));
                // The field takes the dock's place.
                self.rect(109., 170., 142., 26., faded(tone.line), 9.);
                self.rect(110., 171., 140., 24., faded(tone.bg), 8.);
                self.glyph(g::LOCK, 124., 183., 13., faded(tone.dim));
                for i in 0..5 {
                    self.rect(139. + 10. * i as f32, 180., 6., 6., faded(tone.text), 3.);
                }
                self.rect(229., 175., 16., 16., faded(tone.accent), 5.);
            }
            D::Quit => {
                self.veil(0.55 * t);
                self.rect(89., 68., 182., 72., faded(tone.bg), 9.);
                self.rect(119., 84., 122., 7., faded(tone.dim), 3.5);
                self.rect(114., 111., 62., 17., faded(tone.chosen), 5.);
                self.rect(184., 111., 62., 17., faded(tone.accent), 5.);
            }
            D::Overlay => {
                self.veil(0.55 * t);
                self.rect(75., 34., 210., 136., faded(tone.bg), 9.);
                for i in 0..6 {
                    let y = 49. + 19. * i as f32;
                    self.rect(91., y, 19., 9., faded(tone.accent), 3.);
                    self.rect(114., y, 19., 9., faded(tone.chosen), 3.);
                    let length = 112. - 26. * (i % 3) as f32;
                    self.rect(150., y + 2., length, 5., faded(tone.faint), 2.5);
                }
            }
            D::Menu => {
                let (x, y) = (72., 210. - 66. * t);
                self.rect(x - 1., y - 1., 218., 38., faded(tone.line), 9.);
                self.rect(x, y, 216., 36., faded(tone.bg), 8.);
                // The same glyphs as the capture menu itself.
                let tiles = ["\u{f0a6c}", "\u{f0614}", g::MONITOR];
                for (i, glyph) in tiles.into_iter().enumerate() {
                    let x = x + 7. + 38. * i as f32;
                    if i == 0 {
                        self.rect(x, y + 5., 34., 26., faded(tone.press), 5.);
                    }
                    self.glyph(glyph, x + 17., y + 18., 15., faded(tone.text));
                }
                self.rect(x + 124., y + 10., 1., 16., faded(tone.line), 0.);
                self.rect(x + 132., y + 11., 46., 14., faded(tone.track), 5.);
                self.rect(x + 133., y + 12., 16., 12., faded(tone.chosen), 4.);
                self.rect(x + 185., y + 10., 16., 16., faded(tone.chosen), 8.);
            }
            D::Region => {
                let (x, y, w, h) = (58., 45., 240. * t, 114. * t);
                let color = if tone.light {
                    Color::from_rgb8(40, 44, 50)
                } else {
                    tone.field
                };
                // Only what stays outside the frame gets darker.
                let shade = color.scale_alpha(0.55 * (t * 4.).min(1.));
                for (a, b, c, d) in [
                    (0., 0., 360., y),
                    (0., y + h, 360., 210. - y - h),
                    (0., y, x, h),
                    (x + w, y, 360. - x - w, h),
                ] {
                    self.frame
                        .fill_rectangle(Point::new(a, b), Size::new(c, d), shade);
                }
                if t > 0. {
                    self.outline(x, y, w, h, 1.);
                    for (a, b) in [(x, y), (x + w, y), (x, y + h), (x + w, y + h)] {
                        self.rect(a - 4., b - 4., 8., 8., tone.accent, 4.);
                    }
                }
            }
            D::Window => {
                self.veil(0.55 * t);
                self.window(8., 25., 168., 157., Kind::Files, 1.);
                self.outline(8., 25., 168., 157., t);
                self.shutter(92., 104., t);
            }
            D::Screen => {
                self.rect(0., 0., 360., 210., tone.accent.scale_alpha(0.14 * t), 8.);
                self.outline(1.5, 1.5, 357., 207., t);
                self.shutter(180., 105., t);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_show_the_start_play_twice_and_hold_the_end() {
        for start in [0., LOOP] {
            assert_eq!(progress(start + 0.2), 0.);
            assert!((0.4..0.6).contains(&progress(start + 0.63)));
            assert_eq!(progress(start + 1.1), 1.);
        }
        assert_eq!(progress(PLAY), 1.);
        assert_eq!(progress(PLAY + 0.1), 1.);
    }

    #[test]
    fn the_keyboard_stays_inside_the_list() {
        let last = shortcuts().count() - 1;
        let go = |now, k, shift| key(now, k, shift).map(|(next, _)| next);
        assert_eq!(go(0, Named::ArrowUp, false), Some(0));
        assert_eq!(go(0, Named::Tab, false), Some(1));
        assert_eq!(go(1, Named::Tab, true), Some(0));
        assert_eq!(go(last, Named::ArrowDown, false), Some(last));
        assert_eq!(go(3, Named::End, false), Some(last));
        assert_eq!(go(3, Named::ArrowLeft, false), None);
    }

    #[test]
    fn depth_counts_the_headings_above_a_row() {
        let second = GROUPS[0].1.len();
        assert_eq!(depth(0), 0.);
        assert_eq!(depth(second - 1), (second - 1) as f32 * ROW);
        assert_eq!(depth(second), second as f32 * ROW + HEAD);
        let last = shortcuts().count() - 1;
        assert_eq!(depth(last), last as f32 * ROW + 3. * HEAD);
    }

    #[test]
    fn spare_keys_are_bound_in_the_native_session() {
        let native = include_str!("../config/niri/native.kdl");
        for (_, name, _, spare) in shortcuts().filter(|s| !s.3.is_empty()) {
            let key = spare.rsplit(' ').next().unwrap();
            assert!(native.contains(&format!("Ctrl+Alt+{key} ")), "{name}");
        }
    }
}
