//! One visual language for every surface: tones derived from three theme colours,
//! three corner radii, and the small set of controls the panels are built from.
use iced::{
    Alignment::Center,
    Background, Border, Color, Element, Fill, Font, Length, Shadow, Theme, border,
    font::Weight,
    widget::{
        self, button, column, container, pick_list, row, rule, scrollable, slider, svg, text,
        text_input, toggler, tooltip,
    },
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

pub const SANS: Font = Font::with_name("Noto Sans CJK KR");
pub const MEDIUM: Font = Font {
    weight: Weight::Medium,
    ..SANS
};
pub const ICON: Font = Font::with_name("FiraCode Nerd Font Propo");

/// Nested corners stay concentric: a panel, a card inside it, a control inside that.
pub const PANEL: f32 = 18.;
pub const CARD: f32 = 12.;
pub const ITEM: f32 = 9.;
/// Height of the dock at 100%.
pub const DOCK: f32 = 54.;

/// Material Design glyphs from the Nerd Font, so no surface mixes icon families.
pub mod g {
    pub const ADD: &str = "\u{f0415}";
    pub const APPS: &str = "\u{f003b}";
    pub const BACK: &str = "\u{f004d}";
    pub const BELL: &str = "\u{f009a}";
    pub const BELL_OFF: &str = "\u{f009b}";
    pub const BLUETOOTH: &str = "\u{f00af}";
    pub const BLUR: &str = "\u{f00b5}";
    pub const CAMERA: &str = "\u{f0100}";
    pub const CHECK: &str = "\u{f012c}";
    pub const CLOSE: &str = "\u{f0156}";
    pub const DOWN: &str = "\u{f0140}";
    pub const ETHERNET: &str = "\u{f0200}";
    pub const EYE: &str = "\u{f0208}";
    pub const EYE_OFF: &str = "\u{f0209}";
    pub const GEAR: &str = "\u{f0493}";
    pub const KEYBOARD: &str = "\u{f030c}";
    pub const LEFT: &str = "\u{f0141}";
    pub const LOCK: &str = "\u{f033e}";
    pub const LOGOUT: &str = "\u{f0343}";
    pub const MONITOR: &str = "\u{f0379}";
    pub const MOON: &str = "\u{f0594}";
    pub const MOUSE: &str = "\u{f037d}";
    pub const MUSIC: &str = "\u{f075a}";
    pub const NEXT: &str = "\u{f04ad}";
    pub const PALETTE: &str = "\u{f0e0c}";
    pub const PAUSE: &str = "\u{f03e4}";
    pub const PLAY: &str = "\u{f040a}";
    pub const POWER: &str = "\u{f0425}";
    pub const PREVIOUS: &str = "\u{f04ae}";
    pub const REFRESH: &str = "\u{f0450}";
    pub const RESTART: &str = "\u{f0709}";
    pub const RIGHT: &str = "\u{f0142}";
    pub const SEARCH: &str = "\u{f0349}";
    pub const SLEEP: &str = "\u{f0904}";
    pub const SUN: &str = "\u{f00e0}";
    pub const TRASH: &str = "\u{f0a7a}";
    pub const UNDO: &str = "\u{f054d}";
    pub const WALLPAPER: &str = "\u{f0e09}";
    pub const WIFI: &str = "\u{f05a9}";
    pub const WIFI_OFF: &str = "\u{f05aa}";
    pub const WINDOWS: &str = "\u{f05b2}";

    pub fn speaker(muted: bool, volume: u8) -> &'static str {
        match volume {
            _ if muted => "\u{f075f}",
            0 => "\u{f075f}",
            1..=49 => "\u{f0580}",
            _ => "\u{f057e}",
        }
    }
    pub fn battery(charge: u8, charging: bool) -> &'static str {
        const LEVELS: [&str; 10] = [
            "\u{f007a}",
            "\u{f007b}",
            "\u{f007c}",
            "\u{f007d}",
            "\u{f007e}",
            "\u{f007f}",
            "\u{f0080}",
            "\u{f0081}",
            "\u{f0082}",
            "\u{f0079}",
        ];
        if charging {
            "\u{f0084}"
        } else {
            LEVELS[(usize::from(charge) / 10).clamp(1, 10) - 1]
        }
    }
    pub fn signal_arcs(strength: u8) -> usize {
        match strength {
            0..=30 => 0,
            31..=55 => 1,
            56..=78 => 2,
            _ => 3,
        }
    }
    pub fn signal(strength: u8, locked: bool) -> &'static str {
        const LEVELS: [[&str; 2]; 4] = [
            ["\u{f091f}", "\u{f0921}"],
            ["\u{f0922}", "\u{f0924}"],
            ["\u{f0925}", "\u{f0927}"],
            ["\u{f0928}", "\u{f092a}"],
        ];
        LEVELS[signal_arcs(strength)][usize::from(locked)]
    }
}

pub fn mix(a: Color, b: Color, share: f32) -> Color {
    Color::from_rgb(
        a.r + (b.r - a.r) * share,
        a.g + (b.g - a.g) * share,
        a.b + (b.b - a.b) * share,
    )
}

/// Everything the panels paint with. A theme only names a ground, a text and an accent.
#[derive(Debug, Clone, Copy)]
pub struct Tone {
    pub bg: Color,
    pub text: Color,
    pub accent: Color,
    /// Titles and the current choice.
    pub strong: Color,
    /// Supporting words, then things that cannot be used.
    pub dim: Color,
    pub faint: Color,
    /// What a field asks for.
    pub placeholder: Color,
    pub well: Color,
    pub hover: Color,
    pub press: Color,
    pub chosen: Color,
    pub track: Color,
    pub line: Color,
    /// Places to type.
    pub field: Color,
    /// Text on the accent.
    pub on: Color,
    pub warn: Color,
    pub bad: Color,
    /// Saturdays, blue on a Korean calendar whatever the palette is.
    pub blue: Color,
    pub light: bool,
}
/// How different two colours look, as their distance in Oklab. Below 0.1 they are easily mixed up.
fn difference(a: Color, b: Color) -> f32 {
    let lab = |c: Color| {
        let [r, g, b, _] = c.into_linear();
        let cone = |x: f32, y: f32, z: f32| (x * r + y * g + z * b).cbrt();
        let l = cone(0.4122, 0.5363, 0.0514);
        let m = cone(0.2119, 0.6807, 0.1074);
        let s = cone(0.0883, 0.2817, 0.6300);
        [
            0.2105 * l + 0.7936 * m - 0.0041 * s,
            1.9780 * l - 2.4286 * m + 0.4506 * s,
            0.0259 * l + 0.7828 * m - 0.8087 * s,
        ]
    };
    let (a, b) = (lab(a), lab(b));
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}
impl Tone {
    pub fn new(bg: Color, text: Color, accent: Color, light: bool) -> Self {
        let (black, white) = (Color::BLACK, Color::WHITE);
        let hex = |d: u32, l: u32| {
            let v = if light { l } else { d };
            Color::from_rgb8((v >> 16) as u8, (v >> 8) as u8, v as u8)
        };
        // A warning must not look like the current choice.
        let apart = |usual, other| {
            if difference(usual, accent) < 0.08 {
                other
            } else {
                usual
            }
        };
        Self {
            bg,
            text,
            accent,
            strong: mix(text, if light { black } else { white }, 0.75),
            dim: mix(text, bg, if light { 0.18 } else { 0.28 }),
            faint: mix(text, bg, if light { 0.38 } else { 0.5 }),
            placeholder: mix(text, bg, if light { 0.33 } else { 0.4 }),
            well: if light {
                mix(bg, white, 0.6)
            } else {
                mix(bg, text, 0.055)
            },
            hover: mix(bg, text, 0.11),
            press: mix(bg, accent, if light { 0.2 } else { 0.26 }),
            chosen: mix(bg, text, if light { 0.16 } else { 0.22 }),
            track: mix(bg, text, 0.17),
            line: mix(bg, text, if light { 0.2 } else { 0.18 }),
            field: if light { white } else { mix(bg, black, 0.38) },
            on: if light { white } else { mix(bg, black, 0.42) },
            warn: apart(hex(0xf9a56b, 0xa8520a), hex(0xf2d06b, 0x7a6200)),
            bad: apart(hex(0xf38ba8, 0xb3261e), hex(0xff7b72, 0xb0104a)),
            blue: hex(0x8ab4f8, 0x1f5fbf),
            light,
        }
    }
    pub fn of(theme: &Theme) -> Self {
        let p = theme.palette();
        Self::new(
            p.background,
            p.text,
            p.primary,
            !theme.extended_palette().is_dark,
        )
    }
}

// ---- surfaces ---------------------------------------------------------------
pub fn panel_radius(theme: &Theme, radius: f32) -> container::Style {
    let t = Tone::of(theme);
    container::Style {
        background: Some(t.bg.into()),
        text_color: Some(t.text),
        border: border::rounded(radius).width(1).color(t.line),
        ..Default::default()
    }
}
pub fn panel(theme: &Theme) -> container::Style {
    panel_radius(theme, PANEL)
}
pub fn well(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Tone::of(theme).well.into()),
        border: border::rounded(CARD),
        ..Default::default()
    }
}
pub fn hint(theme: &Theme) -> container::Style {
    let t = Tone::of(theme);
    container::Style {
        background: Some(t.strong.into()),
        text_color: Some(t.bg),
        border: border::rounded(7),
        ..Default::default()
    }
}
pub fn card<'a, M: 'a>(body: impl Into<Element<'a, M>>) -> container::Container<'a, M> {
    container(body).width(Fill).padding(12).style(well)
}
/// Rows that belong together share one card and are split by hairlines.
pub fn group<'a, M: 'a>(rows: Vec<Element<'a, M>>) -> Element<'a, M> {
    let mut list = column![];
    for (i, item) in rows.into_iter().enumerate() {
        if i > 0 {
            list = list.push(container(divider()).padding([0, 14]));
        }
        list = list.push(item);
    }
    container(list).width(Fill).style(well).into()
}
pub fn divider<'a>() -> rule::Rule<'a, Theme> {
    rule::horizontal(1).style(|theme: &Theme| rule::Style {
        color: Tone::of(theme).track,
        radius: 0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    })
}

// ---- words and glyphs ---------------------------------------------------------
pub fn strong(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).strong),
    }
}
pub fn dim(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).dim),
    }
}
pub fn faint(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).faint),
    }
}
pub fn accent(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).accent),
    }
}
pub fn warn(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).warn),
    }
}
pub fn blue(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).blue),
    }
}
pub fn bad(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(Tone::of(theme).bad),
    }
}
pub fn icon<'a>(glyph: impl text::IntoFragment<'a>, size: f32) -> text::Text<'a> {
    text(glyph).font(ICON).size(size).line_height(1.0).center()
}
pub fn title<'a>(words: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(words).font(MEDIUM).size(18).style(strong)
}
pub fn heading<'a>(words: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(words).font(MEDIUM).size(13).style(dim)
}
/// "⌘ ⇧ C" as key caps; words that are not keys stay plain.
pub fn keycaps<'a, M: 'a>(keys: &'a str) -> Element<'a, M> {
    keycaps_at(keys, 1.)
}
pub fn keycaps_at<'a, M: 'a>(keys: &'a str, scale: f32) -> Element<'a, M> {
    let mut line = row![].spacing(4. * scale).align_y(Center);
    for key in keys.split_whitespace() {
        line = line.push(match key {
            "/" | "–" | "누르고" | "떼기" => {
                Element::from(text(key).size(12. * scale).style(dim))
            }
            _ => container(text(key).size(12.5 * scale).style(strong).line_height(1.2))
                .padding([3. * scale, 7. * scale])
                .style(move |theme: &Theme| {
                    let t = Tone::of(theme);
                    container::Style {
                        background: Some(t.hover.into()),
                        border: border::rounded(6. * scale).width(1).color(t.line),
                        ..Default::default()
                    }
                })
                .into(),
        });
    }
    line.into()
}

/// Sentences that may take several lines. A line may end between any two Hangul syllables, which
/// cuts words in half, so an invisible joiner holds them together. Only a word longer than the
/// line is still cut.
pub fn prose<'a>(words: &str) -> text::Text<'a> {
    text(whole_words(words)).wrapping(text::Wrapping::WordOrGlyph)
}
fn whole_words(words: &str) -> String {
    let hangul = |c: char| matches!(c, '가'..='힣' | 'ㄱ'..='ㆎ');
    let mut out = String::with_capacity(words.len() * 2);
    let mut before = false;
    for c in words.chars() {
        let now = hangul(c);
        if before && now {
            out.push('\u{2060}');
        }
        out.push(c);
        before = now;
    }
    out
}

// ---- buttons ------------------------------------------------------------------
fn paint(back: Option<Color>, text_color: Color, radius: f32) -> button::Style {
    button::Style {
        background: back.map(Background::from),
        text_color,
        border: border::rounded(radius),
        shadow: Shadow::default(),
        snap: true,
    }
}
/// Nothing until the pointer arrives.
pub fn ghost(theme: &Theme, status: button::Status) -> button::Style {
    let t = Tone::of(theme);
    match status {
        button::Status::Active => paint(None, t.text, ITEM),
        button::Status::Hovered => paint(Some(t.hover), t.strong, ITEM),
        button::Status::Pressed => paint(Some(t.press), t.strong, ITEM),
        button::Status::Disabled => paint(None, t.faint, ITEM),
    }
}
pub fn soft(theme: &Theme, status: button::Status) -> button::Style {
    let t = Tone::of(theme);
    match status {
        button::Status::Active => paint(Some(t.hover), t.text, ITEM),
        button::Status::Hovered => paint(Some(t.chosen), t.strong, ITEM),
        button::Status::Pressed => paint(Some(t.press), t.strong, ITEM),
        button::Status::Disabled => paint(Some(t.well), t.faint, ITEM),
    }
}
pub fn solid(theme: &Theme, status: button::Status) -> button::Style {
    let t = Tone::of(theme);
    match status {
        button::Status::Active => paint(Some(t.accent), t.on, ITEM),
        button::Status::Hovered => paint(Some(mix(t.accent, t.strong, 0.18)), t.on, ITEM),
        button::Status::Pressed => paint(Some(mix(t.accent, t.bg, 0.2)), t.on, ITEM),
        button::Status::Disabled => paint(Some(t.track), t.faint, ITEM),
    }
}
/// A list entry, tab or workspace that may be the current one.
pub fn pick(current: bool) -> impl Fn(&Theme, button::Status) -> button::Style + Copy {
    move |theme, status| {
        let t = Tone::of(theme);
        if current {
            paint(Some(t.press), t.strong, ITEM)
        } else {
            ghost(theme, status)
        }
    }
}
/// Round switches of the control center.
pub fn round(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style + Copy {
    move |theme, status| {
        let mut s = if on {
            solid(theme, status)
        } else {
            soft(theme, status)
        };
        s.border = border::rounded(99);
        s
    }
}
pub fn tip<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    name: impl text::IntoFragment<'a>,
    side: tooltip::Position,
) -> Element<'a, M> {
    tooltip(
        content,
        container(text(name).size(12.5)).padding([3, 8]).style(hint),
        side,
    )
    .gap(5)
    .into()
}
pub fn icon_button<'a, M: Clone + 'a>(
    glyph: &'static str,
    name: &'a str,
    message: Option<M>,
) -> Element<'a, M> {
    tip(
        button(icon(glyph, 17.).width(18).height(18))
            .padding(7)
            .style(ghost)
            .on_press_maybe(message),
        name,
        tooltip::Position::Bottom,
    )
}
pub fn push<'a, M: Clone + 'a>(words: &'a str, message: Option<M>) -> button::Button<'a, M> {
    button(text(words).size(14).center())
        .padding([8, 16])
        .style(soft)
        .on_press_maybe(message)
}
pub fn close<'a, M: Clone + 'a>(message: M) -> Element<'a, M> {
    button(icon(g::CLOSE, 17.).width(18).height(18))
        .padding(7)
        .style(ghost)
        .on_press(message)
        .into()
}
/// A few choices in one track; the current one is raised. Those without words have a name,
/// shown wherever the pointer is on them.
pub fn segments<'a, M: Clone + 'a>(
    options: impl IntoIterator<Item = (Element<'a, M>, &'a str, bool, M)>,
) -> Element<'a, M> {
    let mut line = row![].spacing(2);
    for (label, name, on, message) in options {
        let choice = button(container(label).center_y(20))
            .padding([5, 12])
            .style(move |theme: &Theme, status| {
                let t = Tone::of(theme);
                let mut s = match status {
                    _ if on && t.light => paint(Some(t.bg), t.strong, 7.),
                    _ if on => paint(Some(t.chosen), t.strong, 7.),
                    // The track already has the usual hover colour.
                    button::Status::Hovered => {
                        paint(Some(mix(t.hover, t.chosen, 0.55)), t.text, 7.)
                    }
                    _ => paint(None, t.dim, 7.),
                };
                if on && t.light {
                    s.border = s.border.width(1).color(t.line);
                }
                s
            })
            .on_press(message);
        line = line.push(if name.is_empty() {
            choice.into()
        } else {
            tip(choice, name, tooltip::Position::Bottom)
        });
    }
    container(line)
        .padding(3)
        .style(|theme: &Theme| {
            let t = Tone::of(theme);
            container::Style {
                background: Some(t.hover.into()),
                border: border::rounded(10),
                ..Default::default()
            }
        })
        .into()
}
// ---- inputs --------------------------------------------------------------------
pub fn rail(theme: &Theme, status: slider::Status) -> slider::Style {
    let t = Tone::of(theme);
    slider::Style {
        rail: slider::Rail {
            backgrounds: (t.accent.into(), t.track.into()),
            width: 6.,
            border: border::rounded(3),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle {
                radius: if status == slider::Status::Active {
                    8.
                } else {
                    9.
                },
            },
            background: Color::WHITE.into(),
            border_width: if t.light { 1. } else { 0. },
            border_color: t.faint,
        },
    }
}
pub fn switch(theme: &Theme, status: toggler::Status) -> toggler::Style {
    let t = Tone::of(theme);
    let (on, hot, usable) = match status {
        toggler::Status::Active { is_toggled } => (is_toggled, false, true),
        toggler::Status::Hovered { is_toggled } => (is_toggled, true, true),
        toggler::Status::Disabled { is_toggled } => (is_toggled, false, false),
    };
    let back = match (on, hot) {
        (true, false) => t.accent,
        (true, true) => mix(t.accent, t.strong, 0.18),
        (false, false) => t.track,
        (false, true) => t.chosen,
    };
    toggler::Style {
        background: if usable { back } else { t.track }.into(),
        background_border_width: 0.,
        background_border_color: Color::TRANSPARENT,
        foreground: if usable { Color::WHITE } else { t.faint }.into(),
        foreground_border_width: 0.,
        foreground_border_color: Color::TRANSPARENT,
        text_color: None,
        border_radius: None,
        padding_ratio: 0.12,
    }
}
pub fn field(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let t = Tone::of(theme);
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: t.field.into(),
        border: border::rounded(ITEM)
            .width(1)
            .color(if focused { t.accent } else { t.line }),
        icon: t.dim,
        placeholder: t.placeholder,
        value: t.strong,
        selection: t.press,
    }
}
pub fn list(theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let t = Tone::of(theme);
    pick_list::Style {
        text_color: t.text,
        placeholder_color: t.placeholder,
        handle_color: t.dim,
        background: if status == pick_list::Status::Active {
            t.hover
        } else {
            t.chosen
        }
        .into(),
        border: border::rounded(ITEM),
    }
}
pub fn menu(theme: &Theme) -> widget::overlay::menu::Style {
    let t = Tone::of(theme);
    widget::overlay::menu::Style {
        background: t.bg.into(),
        border: border::rounded(ITEM).width(1).color(t.line),
        text_color: t.text,
        selected_text_color: t.strong,
        selected_background: t.press.into(),
        shadow: Shadow::default(),
    }
}
pub fn arrow() -> pick_list::Handle<Font> {
    pick_list::Handle::Static(pick_list::Icon {
        font: ICON,
        code_point: '\u{f0140}',
        size: Some(16.into()),
        line_height: text::LineHeight::default(),
        shaping: text::Shaping::Basic,
    })
}
pub fn scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let t = Tone::of(theme);
    let bar = |hot: bool| scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: if hot { t.faint } else { t.track }.into(),
            border: border::rounded(3),
        },
    };
    let (down, across) = match status {
        scrollable::Status::Active { .. } => (false, false),
        scrollable::Status::Hovered {
            is_vertical_scrollbar_hovered: v,
            is_horizontal_scrollbar_hovered: h,
            ..
        }
        | scrollable::Status::Dragged {
            is_vertical_scrollbar_dragged: v,
            is_horizontal_scrollbar_dragged: h,
            ..
        } => (v, h),
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: bar(down),
        horizontal_rail: bar(across),
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: t.bg.into(),
            border: border::rounded(99).width(1).color(t.line),
            shadow: Shadow::default(),
            icon: t.dim,
        },
    }
}
/// A list with a slim bar that keeps clear of the rows.
pub fn scrolling<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> scrollable::Scrollable<'a, M> {
    scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(6)
                .scroller_width(6)
                .spacing(6),
        ))
        .style(scroll)
}
pub fn bar<'a>(part: f32) -> widget::ProgressBar<'a> {
    widget::progress_bar(0.0..=1.0, part)
        .girth(4)
        .style(|theme: &Theme| {
            let t = Tone::of(theme);
            widget::progress_bar::Style {
                background: t.track.into(),
                bar: t.accent.into(),
                border: border::rounded(2),
            }
        })
}

/// App icons come as large as 1024 pixels. Drawn at 18 in one step, only a few of those
/// pixels are looked at and thin lines fall apart. So each icon is reduced once, counting
/// every pixel, to twice the drawn size (enough for a display at 200%).
fn reduced(file: &std::path::Path, size: f32) -> widget::image::Handle {
    type Known = HashMap<(PathBuf, u32), widget::image::Handle>;
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
    let side = (size * 2.).ceil() as u32;
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    known
        .entry((file.to_owned(), side))
        .or_insert_with(|| {
            image::open(file)
                .ok()
                .filter(|picture| picture.width().max(picture.height()) > side)
                .map(|picture| {
                    let small = shrink(picture.into_rgba8(), side);
                    let (w, h) = small.dimensions();
                    widget::image::Handle::from_rgba(w, h, small.into_raw())
                })
                .unwrap_or_else(|| file.to_owned().into())
        })
        .clone()
}

/// Colour counts by its opacity, or see-through corners would darken the edge.
fn shrink(picture: image::RgbaImage, side: u32) -> image::RgbaImage {
    let (w, h) = picture.dimensions();
    let ratio = side as f32 / w.max(h) as f32;
    let fit = |v: u32| ((v as f32 * ratio).round() as u32).max(1);
    let mut wide = image::Rgba32FImage::from_fn(w, h, |x, y| {
        let [r, g, b, a] = picture.get_pixel(x, y).0.map(|v| v as f32 / 255.);
        image::Rgba([r * a, g * a, b * a, a])
    });
    wide = image::imageops::resize(
        &wide,
        fit(w),
        fit(h),
        image::imageops::FilterType::CatmullRom,
    );
    image::RgbaImage::from_fn(wide.width(), wide.height(), |x, y| {
        let [r, g, b, a] = wide.get_pixel(x, y).0;
        let a = a.clamp(0., 1.);
        let plain = |v: f32| (v / a.max(1e-4)).clamp(0., 1.);
        image::Rgba([plain(r), plain(g), plain(b), a].map(|v| (v * 255.).round() as u8))
    })
}

/// The name in org.example.Name, but all of "Minecraft 1.21.4" and setup.v1.exe.
pub fn short(window: &str) -> &str {
    let word =
        |part: &&str| part.starts_with(char::is_alphabetic) && !part.contains(char::is_whitespace);
    let parts: Vec<_> = window.split('.').collect();
    match parts[..] {
        [_, _, .., name] if parts.iter().all(word) && !name.eq_ignore_ascii_case("exe") => name,
        _ => window,
    }
}
/// An application icon, or its initial when the theme has none.
pub fn app_icon<'a, M: 'a>(
    path: Option<&std::path::PathBuf>,
    name: &str,
    size: f32,
) -> Element<'a, M> {
    match path {
        Some(file) if file.extension().is_some_and(|s| s == "svg") => {
            svg(file.clone()).width(size).height(size).into()
        }
        Some(file) => widget::image(reduced(file, size))
            .width(size)
            .height(size)
            .into(),
        None => container(
            text(
                short(name)
                    .chars()
                    .next()
                    .unwrap_or('•')
                    .to_uppercase()
                    .to_string(),
            )
            .font(MEDIUM)
            .size(size * 0.55)
            .line_height(1.0),
        )
        .center(size)
        .style(|theme: &Theme| {
            let t = Tone::of(theme);
            container::Style {
                background: Some(t.chosen.into()),
                text_color: Some(t.strong),
                border: border::rounded(6),
                ..Default::default()
            }
        })
        .into(),
    }
}

/// Height a panel needs at this width, so its surface never has an empty half.
pub fn measure<M>(content: Element<'_, M>, width: f32, limit: f32) -> f32 {
    size(content, iced::Size::new(width, limit)).height
}
/// The size something takes when nothing stretches it.
pub fn natural<M>(content: Element<'_, M>, widest: f32) -> iced::Size {
    size(content, iced::Size::new(widest, f32::INFINITY))
}
fn size<M>(mut content: Element<'_, M>, most: iced::Size) -> iced::Size {
    use iced::advanced::{layout::Limits, widget::Tree};
    let renderer = iced::Renderer::new(SANS, 15.into());
    let mut tree = Tree::new(content.as_widget());
    content
        .as_widget_mut()
        .layout(&mut tree, &renderer, &Limits::new(iced::Size::ZERO, most))
        .size()
}
pub fn gap(height: impl Into<Length>) -> widget::Space {
    widget::space().height(height)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn contrast(a: Color, b: Color) -> f32 {
        let (x, y) = (a.relative_luminance() + 0.05, b.relative_luminance() + 0.05);
        x.max(y) / x.min(y)
    }
    #[test]
    fn every_theme_stays_readable() {
        for (name, bg, fg, accent, light) in crate::appearance::variants() {
            let t = Tone::new(bg, fg, accent, light);
            for (what, a, b, least) in [
                ("text", t.text, t.bg, 7.),
                ("dim", t.dim, t.well, 4.5),
                ("choice", t.strong, t.press, 4.5),
                ("accent button", t.on, t.accent, 4.5),
                ("segment", t.dim, t.hover, 4.5),
                ("warning", t.warn, t.bg, 4.5),
                ("error", t.bad, t.bg, 4.5),
                ("saturday", t.blue, t.bg, 4.5),
                ("placeholder", t.placeholder, t.field, 4.5),
                ("faint", t.faint, t.bg, 3.5),
            ] {
                let c = contrast(a, b);
                assert!(c >= least, "{name} light={light} {what}: {c:.2}");
            }
            for (what, a, b) in [
                ("warning and accent", t.warn, t.accent),
                ("error and accent", t.bad, t.accent),
                ("warning and error", t.warn, t.bad),
                ("sunday and saturday", t.bad, t.blue),
            ] {
                let d = difference(a, b);
                assert!(d >= 0.08, "{name} light={light} {what}: {d:.3}");
            }
        }
    }
    #[test]
    fn hangul_words_stay_whole() {
        assert_eq!(whole_words("밥 먹자 ok"), "밥 먹\u{2060}자 ok");
        // The joiner takes no room, and the line breaks before the word instead of inside it.
        let words = "저녁에 시간 되세요 오랜만입니다";
        let size = |words: &str, widest| {
            let line = text(words.to_owned()).wrapping(text::Wrapping::WordOrGlyph);
            natural::<()>(line.into(), widest)
        };
        let whole = whole_words(words);
        let (one, joined) = (size(words, 900.), size(&whole, 900.));
        assert!((one.width - joined.width).abs() < 0.5, "{one:?} {joined:?}");
        let two = size(&whole, one.width - 10.);
        assert_eq!(two.height, 2. * one.height);
        let first = size("저녁에 시간 되세요", 900.).width;
        assert!(two.width <= first + 6., "{} {first}", two.width);
    }
    #[test]
    fn panels_are_as_tall_as_their_content() {
        let view = |n: usize| -> Element<'static, ()> {
            let mut list = widget::column![].spacing(10);
            for _ in 0..n {
                list = list.push(widget::space().height(20));
            }
            container(scrolling(list)).padding(10).into()
        };
        assert_eq!(measure(view(1), 300., 400.), 40.);
        assert_eq!(measure(view(3), 300., 400.), 100.);
        assert_eq!(measure(view(99), 300., 400.), 400.);
    }

    #[test]
    fn a_reduced_icon_keeps_its_lines_and_its_edge() {
        // Black lines every 32 pixels on white, in a picture with see-through corners.
        let big = image::RgbaImage::from_fn(1024, 512, |x, y| {
            if x < 64 || y < 64 {
                image::Rgba([0, 0, 0, 0])
            } else if x % 32 < 8 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([255, 255, 255, 255])
            }
        });
        let small = shrink(big, 16);
        assert_eq!(small.dimensions(), (16, 8));
        // The filter that keeps lines sharp may leave a trace nobody can see.
        assert!(small.get_pixel(0, 0).0[3] <= 3);
        // Every pixel covers two lines, so each has the same grey and none is lost.
        for x in 3..15 {
            let [r, _, _, a] = small.get_pixel(x, 5).0;
            assert!((180..=202).contains(&r) && a == 255, "{x}: {r} {a}");
        }
        let plain = image::RgbaImage::from_fn(640, 640, |x, _| {
            image::Rgba(if x < 320 {
                [0, 0, 0, 0]
            } else {
                [255, 120, 0, 255]
            })
        });
        for p in shrink(plain, 21).pixels().filter(|p| p.0[3] > 20) {
            assert!(p.0[0] > 250 && p.0[2] < 5, "the edge changed colour: {p:?}");
        }
    }
}
