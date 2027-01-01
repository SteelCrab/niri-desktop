use crate::Message;
use iced::{
    Alignment, Color, Element, Fill, Point, Rectangle, Renderer, Size, Theme, mouse,
    widget::{
        button, canvas,
        canvas::{Frame, Geometry},
        column, container, mouse_area, row, scrollable, space, text,
    },
};

const KEYS: [(&str, &str); 24] = [
    ("전체 창 한눈에 보기", "⌘ 누르고 떼기"),
    ("앱 검색", "⌘ D"),
    ("제어센터", "⌘ ⇧ C"),
    ("터미널", "⌘ T"),
    ("기본 단축키 목록", "⌘ ⇧ /"),
    ("창 닫기", "⌘ Q"),
    ("영역 캡처", "Print Screen"),
    ("화면 잠금", "⌘ ⌥ L"),
    ("로그아웃 확인", "⌘ ⇧ E"),
    ("옆 열로 이동", "⌘ ← / →"),
    ("위아래 창으로 이동", "⌘ ↑ / ↓"),
    ("열 또는 창 옮기기", "⌘ ⌃ 방향키"),
    ("열 너비 최대화", "⌘ F"),
    ("전체 화면", "⌘ ⇧ F"),
    ("너비 전환", "⌘ R"),
    ("너비 줄이기 · 늘리기", "⌘ − / ="),
    ("옆 열에 합치기 · 빼기", "⌘ [ / ]"),
    ("탭으로 보기", "⌘ W"),
    ("창 띄우기 · 되돌리기", "⌘ V"),
    ("번호로 이동", "⌘ 1–9"),
    ("다른 작업공간으로 보내기", "⌘ ⌃ 1–9"),
    ("아래 · 위로 이동", "⌘ U / I"),
    ("아래 · 위로 보내기", "⌘ ⌃ U / I"),
    ("다른 모니터로 이동", "⌘ ⇧ 방향키"),
];
pub fn view(idx: usize, phase: f32) -> Element<'static, Message> {
    let mut list = column![].spacing(3);
    for (i, (name, key)) in KEYS.iter().enumerate() {
        let group = match i {
            0 => "자주 쓰는 단축키",
            9 => "창 관리",
            19 => "작업공간과 모니터",
            _ => "",
        };
        if !group.is_empty() {
            list = list.push(container(text(group).size(14)).padding([7, 6]));
        }
        let b = button(
            row![
                text(*name).size(14),
                space::horizontal(),
                text(*key).size(13)
            ]
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding(9)
        .style(if idx == i {
            button::primary
        } else {
            button::text
        })
        .on_press(Message::Hover(i));
        list = list.push(mouse_area(b).on_enter(Message::Hover(i)));
    }
    let right = column![
        text(KEYS[idx].0).size(19),
        text(KEYS[idx].1),
        canvas(Preview(idx, phase)).width(Fill).height(200),
        text("항목 위에 마우스를 올리면 동작을 미리 볼 수 있습니다.").size(13),
        text("⌘ Super     ⇧ Shift     ⌃ Ctrl     ⌥ Alt").size(13)
    ]
    .spacing(14);
    column![
        row![
            text("단축키 안내").size(21),
            space::horizontal(),
            button("×").style(button::text).on_press(Message::Close)
        ]
        .align_y(Alignment::Center),
        row![
            scrollable(list.padding([0, 10])).width(Fill).height(Fill),
            container(right).center_y(Fill).width(Fill).padding(10)
        ]
        .spacing(12)
    ]
    .spacing(10)
    .into()
}
struct Preview(usize, f32);
impl canvas::Program<Message> for Preview {
    type State = ();
    fn draw(
        &self,
        _: &(),
        r: &Renderer,
        theme: &Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(r, b.size());
        let p = theme.palette();
        let e = theme.extended_palette();
        let i = self.0;
        let t = (self.1 * 1.45).min(1.);
        let t = t * t * (3. - 2. * t);
        let mut rect = |x: f32, y: f32, w: f32, h: f32, c: Color| {
            f.fill_rectangle(
                Point::new(x * b.width, y * b.height),
                Size::new(w * b.width, h * b.height),
                c,
            )
        };
        let accent = p.primary;
        let bg = e.background.strong.color;
        let fg = p.background;
        let dim = e.background.weak.color;
        rect(0., 0., 1., 1., bg);
        rect(0.025, 0.03, 0.95, 0.06, fg);
        rect(0.06, 0.045, 0.07, 0.03, accent);
        rect(0.3, 0.91, 0.4, 0.055, fg);
        let (mut x, mut y, mut w, mut h) = (0.04, 0.13, 0.445, 0.73);
        let (mut xx, mut yy, mut ww, mut hh) = (0.51, 0.13, 0.45, 0.73);
        match i {
            0 => {
                h -= 0.23 * t;
                w -= 0.1 * t;
                hh = h;
                ww = w;
                y += 0.11 * t;
                yy = y;
                x += 0.05 * t
            }
            5 => {
                w *= 1. - t;
                xx -= 0.47 * t;
                ww += 0.47 * t
            }
            10 => {
                h = 0.34;
                xx = x;
                yy = 0.52;
                ww = w;
                hh = h
            }
            11 => {
                x += 0.47 * t;
                xx -= 0.47 * t
            }
            12 | 14 | 15 => {
                let z = if i == 12 {
                    0.515
                } else if i == 14 {
                    0.18
                } else {
                    -0.18
                };
                w += z * t;
                xx += z * t;
                ww -= z * t
            }
            13 => {
                x *= 1. - t;
                y *= 1. - t;
                w += (1. - w) * t;
                h += (1. - h) * t
            }
            16 => {
                xx -= 0.47 * t;
                yy += 0.38 * t;
                h -= 0.38 * t;
                hh -= 0.38 * t
            }
            17 => {
                ww -= 0.45 * t;
                w += 0.46 * t;
                xx += 0.45 * t
            }
            18 => {
                x += 0.24 * t;
                y += 0.12 * t;
                h -= 0.17 * t
            }
            19 | 21 => {
                let dir = if i == 19 { -1. } else { 1. };
                y += dir * t;
                yy = y;
                rect(0.06, 0.13 + dir * (t - 1.), 0.88, 0.73, fg)
            }
            20 | 22 => {
                y += if i == 20 { t } else { -t };
                w *= 1. - t * 0.6
            }
            23 => {
                x += 0.47 * t;
                w -= 0.12 * t;
                h -= 0.15 * t;
                y += 0.07 * t
            }
            _ => {}
        }
        for (j, (a, b, c, d)) in [(xx, yy, ww, hh), (x, y, w, h)].into_iter().enumerate() {
            if c <= 0.02 {
                continue;
            }
            let active = if matches!(i, 9 | 10) && t > 0.5 {
                j == 0
            } else {
                j == 1
            };
            rect(a, b, c, d, if active { accent } else { dim });
            rect(a + 0.007, b + 0.012, c - 0.014, d - 0.024, fg);
            for n in 1..=4 {
                rect(
                    a + c * 0.09,
                    b + d * n as f32 * 0.16,
                    c * if n == 1 { 0.45 } else { 0.76 },
                    d * 0.056,
                    if n == 1 { accent } else { bg },
                )
            }
        }
        match i {
            1 => {
                rect(0.16, 0.92 - 0.39 * t, 0.68, 0.37 * t, dim);
                rect(0.21, 0.95 - 0.38 * t, 0.36, 0.05 * t, accent)
            }
            2 => {
                rect(0.98 - 0.48 * t, 0.1, 0.48 * t, 0.55, dim);
                for n in 1..=3 {
                    rect(
                        1.0 - 0.45 * t,
                        0.13 + 0.12 * n as f32,
                        0.38 * t,
                        0.04,
                        accent,
                    )
                }
            }
            3 | 4 | 7 | 8 => {
                let width = if i == 7 { 1. } else { 0.66 };
                rect(
                    0.5 - width * t / 2.,
                    0.5 - 0.32 * t,
                    width * t,
                    0.64 * t,
                    if i == 3 { Color::BLACK } else { dim },
                );
                rect(0.5 - 0.2 * t, 0.5, 0.3 * t, 0.045 * t, accent)
            }
            6 => rect(0.22, 0.33, 0.53 * t, 0.4 * t, Color { a: 0.45, ..accent }),
            _ => {}
        }
        vec![f.into_geometry()]
    }
}
