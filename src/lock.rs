//! The lock screen. It runs in a process of its own, so that neither a fault in the shell nor
//! one in here opens the desktop: niri keeps everything covered until this program says
//! "unlock", and a lock screen that ends in any other way is started again.
mod check;
mod screen;

use crate::{
    ipc,
    rest::{Obstacle, Power},
    system,
    ui::{self, Tone, g},
};
use iced::{
    Alignment::Center,
    Color, Element, Fill, Font, Theme, border,
    font::Weight,
    widget::{button, column, container, row, space, text},
};
use rustix::process::{Pid, Signal, kill_process};
use std::{
    env, fs,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        net::UnixDatagram,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// How the lock screen ended, as its exit code. Anything else is a fault.
const UNLOCKED: u8 = 0;
/// Another lock screen is there already.
const REFUSED: u8 = 10;
/// There is no compositor left to lock.
const GONE: u8 = 11;
/// How long niri may need to finish a lock whose screen died.
const HALFWAY: Duration = Duration::from_secs(10);
/// What a caller waits for on standard output.
pub const LOCKED: &str = "locked";

/// `niri-desktop lock`, and the two programs it is made of.
pub fn run(part: Option<&str>) -> i32 {
    match part {
        Some("--screen") => screen::run().into(),
        Some("--check") => check::run().into(),
        _ => keep(),
    }
}
/// The file may have been replaced by an update while the screen was locked.
fn myself() -> Command {
    let mut command = Command::new("/proc/self/exe");
    command.arg0("niri-desktop").arg("lock");
    command
}
/// The lock screens of this session. The same user may have another session with its own.
fn screens(proc: &Path, session: &[Vec<u8>]) -> Vec<Pid> {
    let here = |dir: &Path| {
        fs::read(dir.join("comm")).is_ok_and(|name| name == b"swaylock\n")
            && fs::read(dir.join("environ")).is_ok_and(|all| {
                let all: Vec<_> = all.split(|byte| *byte == 0).collect();
                session.iter().all(|one| all.contains(&one.as_slice()))
            })
    };
    let all = fs::read_dir(proc).into_iter().flatten().flatten();
    all.filter(|entry| here(&entry.path()))
        .filter_map(|entry| Pid::from_raw(entry.file_name().to_str()?.parse().ok()?))
        .collect()
}
/// Locks, and does not rest until the right password was given.
fn keep() -> i32 {
    // An open panel would hold the keyboard after unlocking.
    if let (Ok(path), Ok(socket)) = (ipc::socket(), UnixDatagram::unbound()) {
        let _ = socket.set_nonblocking(true);
        let _ = socket.send_to(b"close", path);
    }
    // A lock screen that is there already must not open with what was typed before. Programs that
    // do not know this signal ignore it, such as the real swaylock. Nothing is started for this,
    // because the lock must not wait for another program.
    let session = ["XDG_RUNTIME_DIR", "WAYLAND_DISPLAY"].map(|name| {
        let value = env::var_os(name).unwrap_or_default();
        [name.as_bytes(), b"=", value.as_bytes()].concat()
    });
    for screen in screens(Path::new("/proc"), &session) {
        let _ = kill_process(screen, Signal::URG);
    }
    let mut failures = 0;
    let mut died = Instant::now();
    loop {
        let begun = Instant::now();
        let ended = myself().arg("--screen").status();
        let code = ended.as_ref().ok().and_then(|s| s.code());
        match code.and_then(|c| u8::try_from(c).ok()) {
            Some(UNLOCKED) => return 0,
            // After a fault it is most likely our own: niri finishes the lock of a screen that
            // died on the way, and refuses every other one until then.
            Some(REFUSED) if failures == 0 || died.elapsed() > HALFWAY => return 0,
            Some(REFUSED) => {}
            Some(GONE) => return GONE.into(),
            _ => died = Instant::now(),
        }
        // eprintln! would end this program if nobody listens any more.
        let _ = match ended {
            Ok(status) => writeln!(
                std::io::stderr(),
                "The lock screen failed (code {:?}, signal {:?}) and starts again",
                status.code(),
                status.signal()
            ),
            Err(error) => writeln!(
                std::io::stderr(),
                "The lock screen does not start ({error})"
            ),
        };
        failures = if begun.elapsed() > Duration::from_secs(20) {
            1
        } else {
            failures + 1
        };
        // A plain lock screen is better than none.
        if failures % 3 == 0 && Command::new("swaylock").status().is_ok_and(|s| s.success()) {
            return 0;
        }
        thread::sleep(Duration::from_millis(150 * failures.min(20)));
    }
}

// ---- what was typed --------------------------------------------------------------
/// Overwritten before its memory is given back.
#[derive(Default)]
struct Secret(String);
impl Secret {
    /// Never grows beyond the first block, which would leave a copy behind.
    const MOST: usize = 512;
    fn push(&mut self, words: &str) {
        if self.0.capacity() == 0 {
            self.0.reserve_exact(Self::MOST);
        }
        if self.0.len() + words.len() <= Self::MOST {
            self.0.push_str(words);
        }
    }
    fn wipe(&mut self) {
        // SAFETY: zeros are valid text, and the writes stay inside the string.
        for byte in unsafe { self.0.as_bytes_mut() } {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        self.0.clear();
    }
}
impl Drop for Secret {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Verdict {
    Right,
    Wrong,
    /// Nobody could say whether it was right.
    Unknown,
}
#[derive(Debug, Clone, PartialEq)]
enum Msg {
    Reveal,
    Submit,
    Menu,
    Power(Power),
}
/// A key, as far as the lock screen cares.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Key {
    Enter,
    Back,
    /// Everything that was typed goes.
    Clear,
    /// The shortcut that locks the screen.
    Lock,
    Other,
}
/// The three things on the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Clock,
    Field,
    Corner,
}
const PARTS: [Part; 3] = [Part::Clock, Part::Field, Part::Corner];

/// How long a remark stays.
const REMARK: Duration = Duration::from_secs(4);
const SHAKE: Duration = Duration::from_millis(380);
/// Between two pictures of the wave.
const FRAME: Duration = Duration::from_millis(80);

struct Lock {
    theme: Theme,
    typed: Secret,
    reveal: bool,
    caps: bool,
    /// Letters in the password that is being checked, and since when.
    checking: Option<(usize, Instant)>,
    /// The next thing to check. Taken by the caller.
    submitted: Option<Secret>,
    /// Entered while the last one was still being checked.
    next: Option<Secret>,
    /// The screen stays locked even if the password that is being checked is right.
    void: bool,
    /// Sleep or the like, asked for with the mouse. Taken by the caller.
    wanted: Option<Power>,
    remark: Option<(String, Instant)>,
    wrong: Option<Instant>,
    drawn: Instant,
    menu: bool,
    /// Somebody far away cannot switch this computer on again.
    remote: bool,
    /// The account needs no password, so Enter alone opens it.
    open: bool,
    clock: [String; 2],
    battery: Option<(u8, bool)>,
}
impl Lock {
    fn new(theme: Theme, remote: bool) -> Self {
        Self {
            theme,
            typed: Secret::default(),
            reveal: false,
            caps: false,
            checking: None,
            submitted: None,
            next: None,
            void: false,
            wanted: None,
            remark: None,
            wrong: None,
            drawn: Instant::now(),
            menu: false,
            remote,
            open: false,
            clock: now(),
            battery: system::battery(),
        }
    }
    fn say(&mut self, words: impl Into<String>) {
        self.remark = Some((words.into(), Instant::now()));
        self.wrong = None;
    }
    /// What a key press changed.
    fn key(&mut self, key: Key, words: &str) -> bool {
        match key {
            Key::Enter => self.submit(),
            Key::Back => {
                // This takes the Enter back as well.
                if let Some(words) = self.next.take() {
                    self.typed = words;
                }
                self.typed.0.pop();
            }
            Key::Clear => {
                self.menu = false;
                self.typed.wipe();
            }
            Key::Lock => self.relock(),
            Key::Other => {
                if words.is_empty() || words.chars().any(char::is_control) {
                    return false;
                }
                self.typed.push(words);
                // Another computer may send finished letters instead of keys.
                if words
                    .chars()
                    .any(|c| matches!(c, 'ㄱ'..='ㆎ' | '가'..='힣' | 'ᄀ'..='ᇿ'))
                {
                    self.say("한글로 입력되고 있습니다");
                }
            }
        }
        if key != Key::Enter {
            self.next = None;
        }
        if self.typed.0.is_empty() {
            self.reveal = false;
        }
        true
    }
    fn submit(&mut self) {
        if self.typed.0.is_empty() && (self.checking.is_some() || !self.open) {
            return;
        }
        self.next = Some(std::mem::take(&mut self.typed));
        self.reveal = false;
        self.check();
    }
    /// One at a time: a wrong password takes seconds, and the next one is often typed before that.
    fn check(&mut self) {
        if self.checking.is_none()
            && let Some(words) = self.next.take()
        {
            self.checking = Some((words.0.chars().count(), Instant::now()));
            self.submitted = Some(words);
            self.remark = None;
            self.wrong = None;
        }
    }
    /// True when the screen may open.
    fn answer(&mut self, verdict: Verdict, words: String) -> bool {
        self.checking = None;
        if !std::mem::take(&mut self.void) {
            let plain = match verdict {
                Verdict::Right => return true,
                Verdict::Wrong if self.caps => "암호가 맞지 않습니다. Caps Lock이 켜져 있습니다",
                Verdict::Wrong => "암호가 맞지 않습니다",
                Verdict::Unknown => "암호를 확인하지 못했습니다. 다시 입력해 주세요",
            };
            self.say(if words.is_empty() { plain } else { &words });
            self.wrong = Some(Instant::now());
        }
        self.check();
        false
    }
    /// Somebody wants the screen to be locked, so nothing from before opens it any more.
    fn relock(&mut self) {
        self.key(Key::Clear, "");
        self.void = self.checking.is_some();
        self.remark = None;
        self.wrong = None;
    }
    fn update(&mut self, msg: Msg) {
        match msg {
            Msg::Reveal => self.reveal = !self.reveal,
            Msg::Submit => self.submit(),
            Msg::Menu => self.menu = !self.menu,
            Msg::Power(power) => {
                self.relock();
                self.wanted = (!self.remote).then_some(power);
            }
        }
    }
    /// Nobody can be asked for a password here, so nothing is overruled either.
    fn stopped(&mut self, power: Power, why: Obstacle) {
        let why = match why {
            Obstacle::Blocked(why) | Obstacle::Never(why) => format!(": {why}"),
            Obstacle::Far => String::new(),
        };
        self.say(format!("{}{why}", power.stopped()));
    }
    /// The parts that look different now although nobody did anything.
    fn pass(&mut self) -> Vec<Part> {
        let mut changed = vec![];
        let time = now();
        if time != self.clock {
            self.clock = time;
            changed.push(Part::Clock);
            let battery = system::battery();
            if battery != self.battery {
                self.battery = battery;
                changed.push(Part::Corner);
            }
        }
        if self.remark.as_ref().is_some_and(|r| r.1.elapsed() > REMARK) {
            self.remark = None;
            changed.push(Part::Field);
        } else if self.waiting() && self.drawn.elapsed() >= FRAME {
            // Not each time: drawing is what wakes this up again.
            self.drawn = Instant::now();
            changed.push(Part::Field);
        }
        changed
    }
    /// How soon `pass` has to look again.
    fn soon(&self) -> Duration {
        if self.waiting() {
            return FRAME.saturating_sub(self.drawn.elapsed());
        }
        // The clock itself: no timer here counts the time the computer sleeps.
        let rest = self
            .remark
            .as_ref()
            .map(|r| REMARK.saturating_sub(r.1.elapsed()) + Duration::from_millis(5));
        rest.unwrap_or(Duration::MAX).min(Duration::from_secs(1))
    }
    /// A wrong password shakes the field, like a head.
    fn shake(&self) -> Option<f32> {
        let t = self.wrong?.elapsed().as_secs_f32() / SHAKE.as_secs_f32();
        (t < 1.).then(|| (t * std::f32::consts::TAU * 2.5).sin() * 11. * (1. - t).powi(2))
    }
}
fn now() -> [String; 2] {
    use chrono::Datelike;
    let now = chrono::Local::now();
    let day =
        ["월", "화", "수", "목", "금", "토", "일"][now.weekday().num_days_from_monday() as usize];
    [
        now.format("%H:%M").to_string(),
        format!("{}월 {}일 {day}요일", now.month(), now.day()),
    ]
}

// ---- view ------------------------------------------------------------------------
/// The dock's own place and height: the field stands where the search field was.
const FIELD: f32 = 380.;
const ROW: f32 = ui::DOCK;
/// As many as there is room for.
const DOTS: usize = 17;

fn on_picture(theme: &Theme, status: button::Status) -> button::Style {
    let back = match status {
        button::Status::Active | button::Status::Disabled => 0.,
        button::Status::Hovered => 0.18,
        button::Status::Pressed => 0.3,
    };
    button::Style {
        background: Some(Color::WHITE.scale_alpha(back).into()),
        text_color: Color::WHITE,
        ..ui::ghost(theme, status)
    }
}
impl Lock {
    fn view(&self, part: Part) -> Element<'_, Msg> {
        match part {
            Part::Clock => self.time(),
            Part::Field => self.field(),
            Part::Corner => self.corner(),
        }
    }
    fn time(&self) -> Element<'_, Msg> {
        const DIGITS: Font = Font {
            weight: Weight::Light,
            ..ui::SANS
        };
        column![
            text(&self.clock[1]).font(ui::MEDIUM).size(21),
            text(&self.clock[0])
                .font(DIGITS)
                .size(128)
                .line_height(1.05),
        ]
        .align_x(Center)
        .padding([4, 12])
        .into()
    }
    /// Nothing is being typed while a password is checked that may open the screen.
    fn waiting(&self) -> bool {
        self.checking.is_some() && self.typed.0.is_empty() && (!self.void || self.next.is_some())
    }
    fn dots(&self) -> Element<'_, Msg> {
        let (count, phase) = match self.checking.filter(|_| self.waiting()) {
            Some((checked, since)) => {
                let next = self.next.as_ref().map(|words| words.0.chars().count());
                (next.unwrap_or(checked), Some(since.elapsed().as_secs_f32()))
            }
            None => (self.typed.0.chars().count(), None),
        };
        let mut line = row![].spacing(6).align_y(Center);
        for i in 0..count.min(DOTS) {
            // A wave runs through the dots while the password is being checked.
            // Where no more of them fit, the last one answers to each key.
            let more = i + 1 == DOTS && (count - i) % 2 == 0;
            let strength = phase.map_or(if more { 0.35 } else { 1. }, |t| {
                0.3 + 0.7 * (0.5 + 0.5 * (t * 7. - i as f32 * 0.7).sin())
            });
            line = line.push(
                container(space())
                    .width(8)
                    .height(8)
                    .style(move |theme: &Theme| container::Style {
                        background: Some(Tone::of(theme).strong.scale_alpha(strength).into()),
                        border: border::rounded(4),
                        ..Default::default()
                    }),
            );
        }
        line.into()
    }
    fn field(&self) -> Element<'_, Msg> {
        let typed = !self.typed.0.is_empty();
        let words: Element<_> = if self.waiting() || (typed && !self.reveal) {
            self.dots()
        } else if typed {
            // The end is what was typed last.
            let all = self.typed.0.chars().count();
            let end: String = self.typed.0.chars().skip(all.saturating_sub(24)).collect();
            text(end)
                .size(16)
                .style(ui::strong)
                .wrapping(text::Wrapping::None)
                .into()
        } else {
            text("암호")
                .size(15)
                .style(|theme: &Theme| text::Style {
                    color: Some(Tone::of(theme).placeholder),
                })
                .into()
        };
        let wrong = self.wrong.is_some() && self.remark.is_some();
        let tool = |glyph, msg| {
            button(ui::icon(glyph, 18.).width(20).height(20))
                .padding(7)
                .on_press(msg)
        };
        let inner = row![
            container(ui::icon(g::LOCK, 18.).style(if wrong { ui::bad } else { ui::dim }))
                .width(22),
            container(words).width(Fill).clip(true),
            self.caps
                .then(|| ui::icon("\u{f0632}", 18.).style(ui::warn)),
            typed.then(|| {
                let glyph = if self.reveal {
                    "\u{f0209}"
                } else {
                    "\u{f0208}"
                };
                tool(glyph, Msg::Reveal).style(ui::ghost)
            }),
            typed.then(|| tool("\u{f0054}", Msg::Submit).style(ui::solid)),
        ]
        .spacing(8)
        .align_y(Center);
        let field = container(inner)
            .width(FIELD)
            .center_y(ROW)
            .padding(iced::Padding::from([0, 10]).left(16))
            .style(move |theme: &Theme| {
                let mut style = ui::panel(theme);
                if wrong {
                    style.border = style.border.color(Tone::of(theme).bad);
                }
                style
            });
        // Its place is kept, so that the field does not jump.
        let remark = container(self.remark.as_ref().map(|(words, _)| {
            container(text(words).size(13.5).center())
                .padding([6, 12])
                .style(ui::hint)
        }))
        .center_x(Fill)
        .align_bottom(56);
        column![remark, field]
            .spacing(10)
            .width(FIELD + 24.)
            .align_x(Center)
            .into()
    }
    fn corner(&self) -> Element<'_, Msg> {
        let battery = self.battery.map(|(charge, charging)| {
            row![
                ui::icon(g::battery(charge, charging), 18.),
                text(format!("{charge}%")).size(14).font(ui::MEDIUM)
            ]
            .spacing(5)
            .align_y(Center)
        });
        let power = (!self.remote).then(|| {
            button(ui::icon(g::POWER, 20.).width(22).height(22))
                .padding(8)
                .style(on_picture)
                .on_press(Msg::Menu)
        });
        let item = |glyph, name, power| {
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
            .on_press(Msg::Power(power))
        };
        let menu = self.menu.then(|| {
            container(column![
                item(g::SLEEP, "절전", Power::Sleep),
                item(g::RESTART, "다시 시작", Power::Restart),
                item(g::POWER, "전원 끄기", Power::Off),
            ])
            .width(176)
            .padding(7)
            .style(ui::panel)
        });
        let line = row![battery, power].spacing(12).align_y(Center).height(40);
        column![line, menu]
            .spacing(6)
            .width(190)
            .height(190)
            .align_x(iced::Right)
            .into()
    }
}
/// Tell whoever waits for it that nothing can be seen any more.
fn report_locked() {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{LOCKED}").and_then(|()| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lock() -> Lock {
        Lock::new(Theme::Dark, false)
    }
    fn type_in(lock: &mut Lock, words: &str) {
        for c in words.chars() {
            lock.key(Key::Other, c.encode_utf8(&mut [0; 4]));
        }
    }
    #[test]
    fn only_the_right_password_opens() {
        let mut lock = lock();
        type_in(&mut lock, "secret");
        lock.key(Key::Enter, "\r");
        assert_eq!(lock.submitted.take().unwrap().0, "secret");
        assert!(lock.typed.0.is_empty());
        // What is typed meanwhile is the start of the next try.
        type_in(&mut lock, "no");
        for verdict in [Verdict::Wrong, Verdict::Unknown] {
            assert!(!lock.answer(verdict, String::new()));
            assert!(lock.remark.is_some() && lock.wrong.is_some());
        }
        assert_eq!(lock.typed.0, "no");
        assert!(lock.answer(Verdict::Right, String::new()));
    }
    /// How many dots the field shows, and whether the wave runs through them.
    fn seen(lock: &Lock) -> (usize, bool) {
        let wide = ui::natural(lock.dots(), 900.).width as usize;
        ((wide + 6) / 14, lock.waiting())
    }
    fn enter(lock: &mut Lock, words: &str) {
        type_in(lock, words);
        lock.key(Key::Enter, "\r");
    }
    fn sent(lock: &mut Lock) -> Option<String> {
        lock.submitted.take().map(|words| words.0.clone())
    }
    #[test]
    fn a_mistake_can_be_corrected_while_it_is_checked() {
        let mut lock = lock();
        for verdict in [Verdict::Wrong, Verdict::Unknown] {
            enter(&mut lock, "seecret");
            assert_eq!(sent(&mut lock).unwrap(), "seecret");
            lock.key(Key::Enter, "\r");
            assert_eq!(seen(&lock), (7, true), "a second Enter changes nothing");
            type_in(&mut lock, "secret");
            lock.reveal = true;
            assert_eq!(seen(&lock), (6, false));
            lock.update(Msg::Submit);
            assert!(seen(&lock) == (6, true) && !lock.reveal);
            assert_eq!(sent(&mut lock), None, "one check at a time");
            assert!(!lock.answer(verdict, String::new()));
            assert_eq!(sent(&mut lock).unwrap(), "secret");
            assert!(seen(&lock) == (6, true) && lock.remark.is_none());
            assert!(!lock.answer(verdict, String::new()));
            assert!(sent(&mut lock).is_none() && lock.remark.is_some());
            assert_eq!(seen(&lock), (0, false));
        }
    }
    #[test]
    fn only_what_was_entered_last_is_checked() {
        for (key, words, left) in [
            (Key::Other, "s", "s"),
            (Key::Back, "", "secre"),
            (Key::Clear, "", ""),
        ] {
            let mut lock = lock();
            enter(&mut lock, "seecret");
            sent(&mut lock);
            enter(&mut lock, "secret");
            lock.key(key, words);
            let dots = if left.is_empty() { 7 } else { left.len() };
            assert_eq!(seen(&lock), (dots, left.is_empty()));
            assert!(!lock.answer(Verdict::Wrong, String::new()));
            assert!(sent(&mut lock).is_none() && lock.remark.is_some());
            assert_eq!(lock.typed.0, left);
        }
        let mut lock = lock();
        enter(&mut lock, "seecret");
        sent(&mut lock);
        enter(&mut lock, "secrte");
        enter(&mut lock, "secret");
        assert!(!lock.answer(Verdict::Wrong, String::new()));
        assert_eq!(sent(&mut lock).unwrap(), "secret");
    }
    #[test]
    fn nothing_from_before_a_new_lock_opens_it() {
        let asks: [fn(&mut Lock); 3] = [
            Lock::relock,
            |lock| assert!(lock.key(Key::Lock, "")),
            |lock| {
                lock.update(Msg::Power(Power::Sleep));
                assert_eq!(lock.wanted, Some(Power::Sleep));
            },
        ];
        for ask in asks {
            let mut lock = lock();
            type_in(&mut lock, "secret");
            ask(&mut lock);
            lock.key(Key::Enter, "\r");
            assert_eq!(sent(&mut lock), None, "typed");
            enter(&mut lock, "sercet");
            sent(&mut lock);
            enter(&mut lock, "secret");
            ask(&mut lock);
            assert_eq!(seen(&lock), (0, false), "the field of a new lock is empty");
            assert!(!lock.answer(Verdict::Wrong, String::new()));
            assert_eq!(sent(&mut lock), None, "waiting");
            assert!(lock.remark.is_none(), "nobody is there to read it");
            enter(&mut lock, "sercet");
            assert!(!lock.answer(Verdict::Wrong, String::new()));
            ask(&mut lock);
            assert!(lock.remark.is_none() && lock.wrong.is_none());
            enter(&mut lock, "secret");
            sent(&mut lock);
            ask(&mut lock);
            enter(&mut lock, "secret");
            assert_eq!(seen(&lock), (6, true));
            assert!(!lock.answer(Verdict::Right, String::new()), "checked");
            assert_eq!(sent(&mut lock).unwrap(), "secret", "typed after it");
            assert!(lock.answer(Verdict::Right, String::new()));
        }
    }
    #[test]
    fn only_the_lock_screens_of_this_session_are_told() {
        let proc = env::temp_dir().join(format!("niri-lock-{}", std::process::id()));
        for (id, name, display, folder) in [
            ("11", "swaylock", "wayland-1", "/run/user/7"),
            ("12", "swaylock", "wayland-10", "/run/user/7"),
            ("13", "swaylock", "wayland-1", "/tmp/run"),
            ("14", "niri-desktop", "wayland-1", "/run/user/7"),
            ("self", "swaylock", "wayland-1", "/run/user/7"),
        ] {
            let at = proc.join(id);
            let all = format!("A=1\0WAYLAND_DISPLAY={display}\0XDG_RUNTIME_DIR={folder}\0");
            fs::create_dir_all(&at).unwrap();
            fs::write(at.join("comm"), format!("{name}\n")).unwrap();
            fs::write(at.join("environ"), all).unwrap();
        }
        // This one ends at the very moment.
        fs::create_dir_all(proc.join("15")).unwrap();
        let session = ["XDG_RUNTIME_DIR=/run/user/7", "WAYLAND_DISPLAY=wayland-1"];
        let found = screens(&proc, &session.map(|one| one.as_bytes().to_vec()));
        fs::remove_dir_all(&proc).unwrap();
        assert_eq!(found, [Pid::from_raw(11).unwrap()]);
    }
    #[test]
    fn an_empty_field_is_not_a_guess() {
        let mut lock = lock();
        lock.key(Key::Enter, "\r");
        assert!(lock.submitted.is_none() && lock.checking.is_none());
        lock.open = true;
        lock.key(Key::Enter, "\r");
        assert_eq!(lock.submitted.take().unwrap().0, "");
    }
    #[test]
    fn keys_edit_the_field() {
        let mut lock = lock();
        type_in(&mut lock, "ab한");
        assert!(lock.remark.is_some(), "Hangul needs a remark");
        lock.key(Key::Back, "\u{8}");
        assert_eq!(lock.typed.0, "ab");
        lock.reveal = true;
        assert!(!lock.key(Key::Other, "\u{1b}"));
        assert!(!lock.key(Key::Other, ""));
        lock.key(Key::Clear, "");
        assert!(lock.typed.0.is_empty() && !lock.reveal);
        lock.key(Key::Back, "");
    }
    #[test]
    fn secrets_are_overwritten_and_never_move() {
        let mut secret = Secret::default();
        secret.push("hunter2");
        let (at, room) = (secret.0.as_ptr(), secret.0.capacity());
        for _ in 0..200 {
            secret.push("hunter2");
        }
        assert_eq!((secret.0.as_ptr(), secret.0.capacity()), (at, room));
        assert!(secret.0.len() <= Secret::MOST);
        secret.wipe();
        // SAFETY: the block is still owned by the string and was written to before.
        let left = unsafe { std::slice::from_raw_parts(at, 7) };
        assert_eq!(left, [0; 7]);
    }
    #[test]
    fn nobody_far_away_can_switch_the_computer_off() {
        let mut lock = lock();
        lock.remote = true;
        lock.update(Msg::Power(Power::Sleep));
        assert_eq!(lock.wanted, None);
        let far = ui::natural(lock.corner(), 400.);
        assert_eq!(far.width, 190.);
    }
    #[test]
    fn the_shaking_ends_where_it_began() {
        let mut lock = lock();
        assert_eq!(lock.shake(), None);
        lock.wrong = Some(Instant::now());
        assert!(lock.shake().unwrap().abs() < 11.);
        lock.wrong = Some(Instant::now() - SHAKE);
        assert_eq!(lock.shake(), None);
    }
}
