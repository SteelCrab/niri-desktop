//! What happens when nobody uses the computer: the screen goes dark, the desktop is locked and
//! the computer sleeps. Nothing of it happens by itself until it is chosen in the settings.
use crate::{Message, ipc, system, wire};
use iced::futures::{SinkExt, Stream, StreamExt, channel::mpsc::Sender, stream};
use iced::keyboard::key::Named;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    path::PathBuf,
    process::Stdio,
    sync::{LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::watch,
    time::{sleep, timeout},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use zbus::{
    Proxy,
    proxy::MethodFlags,
    zvariant::{OwnedFd, OwnedObjectPath},
};

const LOGIN: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    Dark,
    Lock,
    /// Sleep while running on the battery, and while connected to power.
    Sleep,
    SleepPlugged,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lid {
    Nothing,
    Lock,
    Sleep,
}
/// The choices, as they are saved. Times are in minutes, and 0 means never.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    dark: u32,
    lock: u32,
    sleep: u32,
    plugged: u32,
    /// Lock before sleeping, whoever sends the computer to sleep.
    guard: bool,
    /// `None` leaves the lid to the system.
    pub lid: Option<Lid>,
}
impl Plan {
    pub fn read(saved: &Value) -> Self {
        let minutes = |key: &str| saved[key].as_u64().map_or(0, |m| m.min(24 * 60) as u32);
        Self {
            dark: minutes("dark"),
            lock: minutes("lock"),
            sleep: minutes("sleep"),
            plugged: minutes("sleep_ac"),
            guard: saved["lock_sleep"] != false,
            lid: match saved["lid"].as_str() {
                Some("nothing") => Some(Lid::Nothing),
                Some("lock") => Some(Lid::Lock),
                Some("sleep") => Some(Lid::Sleep),
                _ => None,
            },
        }
    }
    fn times(&self) -> BTreeMap<What, u32> {
        [
            (What::Dark, self.dark),
            (What::Lock, self.lock),
            (What::Sleep, self.sleep),
            (What::SleepPlugged, self.plugged),
        ]
        .into_iter()
        .filter(|(_, minutes)| *minutes > 0)
        .collect()
    }
}
static PLAN: LazyLock<watch::Sender<Plan>> =
    LazyLock::new(|| watch::Sender::new(Plan::read(&Value::Null)));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Sleep,
    Restart,
    Off,
}
impl Power {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sleep => "절전",
            Self::Restart => "다시 시작",
            Self::Off => "전원 끄기",
        }
    }
    pub fn stopped(self) -> &'static str {
        match self {
            Self::Sleep => "절전할 수 없습니다",
            Self::Restart => "다시 시작할 수 없습니다",
            Self::Off => "전원을 끌 수 없습니다",
        }
    }
    /// The question whether it is possible, the request itself, and what programs hold back.
    fn words(self) -> [&'static str; 3] {
        match self {
            Self::Sleep => ["CanSuspend", "SuspendWithFlags", "sleep"],
            Self::Restart => ["CanReboot", "RebootWithFlags", "shutdown"],
            Self::Off => ["CanPowerOff", "PowerOffWithFlags", "shutdown"],
        }
    }
}
/// Why the computer should not do it now.
#[derive(Debug, Clone, PartialEq)]
pub enum Obstacle {
    /// Somebody looks at it from another computer, which cannot switch it on again.
    Far,
    /// A program or another user is in the way. This can be overruled.
    Blocked(String),
    Never(String),
}
#[derive(Debug, Clone)]
pub enum Msg {
    /// Nobody has touched anything for the chosen time, or somebody came back.
    Idle(What, bool),
    Lid(bool),
    /// The computer woke up.
    Woke,
    /// Another program asks for the lock screen.
    Lock,
    /// The button was pressed, and this is in the way.
    Checked(Power, Option<Obstacle>),
    /// Do it nevertheless, or put the question away.
    Answer(bool),
    Failed(Power, String),
    Awake(bool),
}
#[derive(Default)]
pub struct Rest {
    idle: BTreeMap<What, bool>,
    /// When it last tried to sleep by itself. Something may have been in the way.
    tried: Option<Instant>,
    /// The plug as it was last seen, and since when the computer runs like that without a break.
    plugged: Option<bool>,
    since: Option<Instant>,
    closed: Option<bool>,
    /// When the closed lid was last acted upon.
    shut: Option<Instant>,
    /// Nothing happens by itself until this is switched off.
    pub awake: bool,
    pub question: Option<(Power, Obstacle)>,
    asked: Option<Instant>,
    /// The answer with the ring of the keyboard. False puts the question away.
    pub focus: Option<bool>,
    pub remote: bool,
    /// The lowest charge that was announced since the computer was last plugged in.
    warned: Option<u8>,
}
/// What the shell has to do now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Nothing,
    Dark,
    Lock,
    /// True to do it although something is in the way.
    Power(Power, bool),
    /// Sleep unless anything is in the way.
    Check,
    /// The lid is closed: sleep, or lock at least. True to lock.
    Shut(bool),
}
impl Rest {
    pub fn new(remote: bool) -> Self {
        mark(false);
        Self {
            remote,
            ..Default::default()
        }
    }
    pub fn plan(&self, saved: &Value) {
        let plan = Plan::read(saved);
        PLAN.send_if_modified(|now| std::mem::replace(now, plan) != plan);
    }
    /// `docked` means that the desktop goes on on another monitor when the lid is closed.
    pub fn update(&mut self, msg: Msg, docked: bool) -> Act {
        match msg {
            Msg::Idle(what, idle) => {
                self.idle.insert(what, idle);
                self.tried = None;
                match what {
                    _ if !idle || self.awake => Act::Nothing,
                    // It is this very screen that is seen on the other computer.
                    What::Dark if self.remote => Act::Nothing,
                    What::Dark => Act::Dark,
                    What::Lock => Act::Lock,
                    _ => self.due(),
                }
            }
            Msg::Lid(closed) => {
                // Found closed at the start, nobody has just closed it: who is here, and with
                // which monitors, may be known only a little later.
                let before = self.closed.replace(closed);
                self.shut = (before != Some(false)).then(Instant::now);
                self.shut(docked)
            }
            Msg::Woke => {
                self.since = Some(Instant::now());
                Act::Nothing
            }
            Msg::Lock => Act::Lock,
            Msg::Checked(power, None) => Act::Power(power, false),
            Msg::Checked(power, Some(obstacle)) => self.ask(power, obstacle),
            Msg::Answer(yes) => match self.question.take() {
                Some((power, obstacle)) if yes => {
                    Act::Power(power, matches!(obstacle, Obstacle::Blocked(_)))
                }
                _ => Act::Nothing,
            },
            Msg::Failed(power, words) => self.ask(power, Obstacle::Never(words)),
            Msg::Awake(on) => {
                self.awake = on;
                mark(on);
                Act::Nothing
            }
        }
    }
    fn ask(&mut self, power: Power, obstacle: Obstacle) -> Act {
        self.question = Some((power, obstacle));
        self.asked = Some(Instant::now());
        self.focus = None;
        Act::Nothing
    }
    /// The question took the place of the menu a moment ago. The second half of a double click
    /// on the menu is no answer to it.
    pub fn unread(&self) -> bool {
        self.asked
            .is_some_and(|at| at.elapsed() < Duration::from_millis(600))
    }
    /// Tab and the arrows choose an answer, Enter gives it.
    pub fn key(&mut self, key: Named) -> Option<bool> {
        let (_, obstacle) = self.question.as_ref()?;
        match key {
            Named::Enter | Named::Space => return Some(self.focus.unwrap_or(false)),
            Named::Tab
            | Named::ArrowLeft
            | Named::ArrowRight
            | Named::ArrowUp
            | Named::ArrowDown => {
                let both = !matches!(obstacle, Obstacle::Never(_));
                self.focus = Some(self.focus.is_some_and(|yes| !yes && both));
            }
            _ => {}
        }
        None
    }
    /// What a closed lid asks for. Asked again and again too, because the other monitor may be
    /// unplugged later, and something else may wake the computer. No clock here runs while it
    /// sleeps, so after waking up the monitors have a minute to come back.
    pub fn shut(&mut self, docked: bool) -> Act {
        if self.closed != Some(true) || self.remote {
            return Act::Nothing;
        }
        // The pause begins anew when the other monitor goes away: it may only flicker.
        if docked {
            self.shut = Some(Instant::now());
            return Act::Nothing;
        }
        if self.shut.is_some_and(|at| at.elapsed() < AGAIN) {
            return Act::Nothing;
        }
        self.shut = Some(Instant::now());
        let plan = PLAN.borrow();
        match plan.lid {
            Some(Lid::Lock) => Act::Lock,
            Some(Lid::Sleep) => Act::Shut(plan.guard),
            _ => Act::Nothing,
        }
    }
    /// Whether it is time to sleep. Asked again and again, because the plug may be pulled and
    /// a program that kept the computer awake may end later.
    pub fn due(&mut self) -> Act {
        // Without a battery it is always plugged in.
        let plugged = system::battery().is_none_or(|(_, plugged)| plugged);
        if self.plugged.replace(plugged).is_some_and(|p| p != plugged) {
            self.since = Some(Instant::now());
        }
        if self.awake || self.remote {
            return Act::Nothing;
        }
        let is = |what| self.idle.get(&what).copied().unwrap_or_default();
        if !is(What::Sleep) && !is(What::SleepPlugged) {
            return Act::Nothing;
        }
        let plan = *PLAN.borrow();
        let (wanted, minutes) = if plugged {
            (What::SleepPlugged, plan.plugged)
        } else {
            (What::Sleep, plan.sleep)
        };
        let whole = Duration::from_millis(u64::from(minutes) * u64::from(unit()));
        let again = self.tried.is_none_or(|at| at.elapsed() > AGAIN);
        if !is(wanted) || !again || self.since.is_some_and(|at| at.elapsed() < whole) {
            return Act::Nothing;
        }
        self.tried = Some(Instant::now());
        Act::Check
    }
    /// A word about an empty battery, once for each step.
    pub fn charge(&mut self, battery: Option<(u8, bool)>) -> Option<String> {
        let (charge, plugged) = battery?;
        if plugged {
            self.warned = None;
            return None;
        }
        let step = [5, 15].into_iter().find(|step| charge <= *step)?;
        if self.warned.is_some_and(|before| before <= step) {
            return None;
        }
        self.warned = Some(step);
        Some(format!("배터리 {charge}%"))
    }
}

/// The lock screen is a program of its own and looks for this file.
fn sign() -> Option<PathBuf> {
    // Tests leave the running desktop alone.
    let root = env::var_os("XDG_RUNTIME_DIR").filter(|_| !cfg!(test))?;
    Some(PathBuf::from(root).join("niri-desktop.awake"))
}
fn mark(on: bool) {
    let Some(path) = sign() else { return };
    let _ = if on {
        std::fs::write(path, "")
    } else {
        std::fs::remove_file(path)
    };
}
pub fn kept_awake() -> bool {
    sign().is_some_and(|path| path.exists())
}
/// Between two tries to sleep while something is in the way.
const AGAIN: Duration = Duration::from_secs(60);

// ---- asking the system -------------------------------------------------------------
async fn login(bus: &zbus::Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(bus, LOGIN, PATH, MANAGER).await
}
type Inhibitor = (String, String, String, String, u32, u32);
fn reason(who: &str, why: &str) -> String {
    match who {
        // gdm gives the name of its account.
        "root" | "gdm3" | "gdm" if why.contains("Remote") => {
            "GNOME 원격 접속이 열려 있습니다".into()
        }
        "APT" | "Package Updater" => "업데이트를 설치하고 있습니다".into(),
        "" => why.into(),
        // Most of them explain themselves in English only.
        _ if why.chars().any(|c| ('가'..='힣').contains(&c)) => format!("{who}: {why}"),
        _ => format!("{who}에서 막고 있습니다"),
    }
}
fn blocker(all: &[Inhibitor], kinds: &[&str]) -> Option<String> {
    all.iter()
        .find(|(what, _, _, mode, ..)| {
            mode == "block" && what.split(':').any(|w| kinds.contains(&w))
        })
        .map(|(_, who, why, ..)| reason(who, why))
}
/// What speaks against it now. Without this, the system just refuses and says nothing.
/// `alone` is for the computer that does it by itself: then a program that only wants it to
/// stay awake counts too.
pub async fn obstacle(power: Power, remote: bool, alone: bool) -> Option<Obstacle> {
    let [can, _, kind] = power.words();
    let ask = async {
        let bus = zbus::Connection::system().await?;
        let login = login(&bus).await?;
        let able: String = login.call(can, &()).await?;
        let all: Vec<Inhibitor> = login.call("ListInhibitors", &()).await?;
        zbus::Result::Ok((able, all))
    };
    let Ok(Ok((able, all))) = timeout(Duration::from_secs(4), ask).await else {
        return Some(Obstacle::Never(SILENT.into()));
    };
    if matches!(able.as_str(), "na" | "no") {
        return Some(Obstacle::Never("이 컴퓨터가 지원하지 않습니다".into()));
    }
    let kinds: &[&str] = if alone { &[kind, "idle"] } else { &[kind] };
    blocker(&all, kinds)
        .map(Obstacle::Blocked)
        // After a restart it is there again.
        .or_else(|| (remote && power != Power::Restart).then_some(Obstacle::Far))
}
const SILENT: &str = "시스템이 대답하지 않습니다";
/// Says why it did not work. The system may ask for a password, if there is somebody to ask.
pub async fn go(power: Power, force: bool, ask: bool) -> Option<String> {
    let [_, method, _] = power.words();
    let call = async {
        let bus = zbus::Connection::system().await?;
        // SD_LOGIND_SKIP_INHIBITORS
        let flags = if force { 1_u64 << 4 } else { 0 };
        let may_ask = if ask {
            MethodFlags::AllowInteractiveAuth.into()
        } else {
            Default::default()
        };
        login(&bus)
            .await?
            .call_with_flags::<_, _, ()>(method, may_ask, &flags)
            .await
    };
    Some(match call.await.err()? {
        zbus::Error::MethodError(name, words, _) => match name.as_str() {
            "org.freedesktop.DBus.Error.AccessDenied"
            | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired" => {
                "관리자 승인이 필요합니다".into()
            }
            _ => words.unwrap_or_else(|| name.to_string()),
        },
        _ => SILENT.into(),
    })
}
/// Sleep without a button: nobody is there to answer a question or to read why not.
/// True when the computer stays awake.
pub async fn nap(remote: bool, alone: bool) -> bool {
    let why = match obstacle(Power::Sleep, remote, alone).await {
        Some(_) => return true,
        None => go(Power::Sleep, false, false).await,
    };
    why.inspect(|why| eprintln!("The computer does not sleep ({why})"))
        .is_some()
}
/// What the system does by itself when the lid is closed, or `None` without a lid.
pub fn lid_policy() -> Option<Lid> {
    *LID.lock().unwrap()
}
static LID: Mutex<Option<Lid>> = Mutex::new(None);
fn has_lid() -> bool {
    std::fs::read_dir("/proc/acpi/button/lid").is_ok_and(|mut lids| lids.next().is_some())
}
/// Starts the lock screen and waits until nothing can be seen any more.
async fn lock_and_wait() {
    let child = tokio::process::Command::new("/proc/self/exe")
        .arg0("niri-desktop")
        .arg("lock")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else { return };
    if let Some(out) = child.stdout.take() {
        // It ends at once if the screen is locked already.
        let mut lines = BufReader::new(out).lines();
        let _ = timeout(Duration::from_secs(8), lines.next_line()).await;
    }
    tokio::spawn(async move { child.wait().await });
}

// ---- listening -----------------------------------------------------------------------
pub fn events() -> impl Stream<Item = Message> {
    iced::stream::channel(8, async move |mut out: Sender<Message>| {
        let mut pause = 5;
        loop {
            let begun = Instant::now();
            if let Err(error) = follow(&mut out).await {
                eprintln!("No word from the login manager ({error})");
            }
            if out.is_closed() {
                return;
            }
            if begun.elapsed() > Duration::from_secs(60) {
                pause = 5;
            }
            sleep(Duration::from_secs(pause)).await;
            pause = (pause * 2).min(300);
        }
    })
}
/// This session's place on the bus. The shell is a service of the user, so the system cannot
/// always tell from the process alone.
async fn session(bus: &zbus::Connection, login: &Proxy<'_>) -> zbus::Result<Proxy<'static>> {
    let id = match env::var("XDG_SESSION_ID") {
        Ok(id) if !id.is_empty() => id,
        _ => {
            let auto = format!("{PATH}/session/auto");
            Proxy::new(bus, LOGIN, auto, SESSION)
                .await?
                .get_property("Id")
                .await?
        }
    };
    let path: OwnedObjectPath = login.call("GetSession", &(id,)).await?;
    Proxy::new(bus, LOGIN, path, SESSION).await
}
async fn hold(login: &Proxy<'_>, what: &str, why: &str, mode: &str) -> Option<OwnedFd> {
    login
        .call("Inhibit", &(what, "niri-desktop", why, mode))
        .await
        .inspect_err(|error| eprintln!("The computer may not wait for us ({error})"))
        .ok()
}
async fn follow(out: &mut Sender<Message>) -> zbus::Result<()> {
    let bus = zbus::Connection::system().await?;
    let login = login(&bus).await?;
    let mut naps = login.receive_signal("PrepareForSleep").await?;
    let mut lids = login.receive_property_changed::<bool>("LidClosed").await;
    // Only another program's wish to lock needs the session.
    let mut locks = match session(&bus, &login).await {
        Ok(session) => session.receive_signal("Lock").await?.boxed(),
        Err(error) => {
            eprintln!("This session is unknown to the login manager ({error})");
            stream::pending().boxed()
        }
    };
    let mut plan = PLAN.subscribe();
    let (mut nap, mut lid) = (None, None);
    let mut closed = login.get_property::<bool>("LidClosed").await.ok();
    if let Some(closed) = closed {
        let _ = out.send(Message::Rest(Msg::Lid(closed))).await;
    }
    if has_lid() {
        let policy: String = login.get_property("HandleLidSwitch").await?;
        *LID.lock().unwrap() = Some(match policy.as_str() {
            "ignore" => Lid::Nothing,
            "lock" => Lid::Lock,
            _ => Lid::Sleep,
        });
    }
    loop {
        // The system waits for the first one before it sleeps, and leaves the lid to the other.
        let now = *plan.borrow_and_update();
        if !now.guard {
            nap = None;
        } else if nap.is_none() {
            nap = hold(&login, "sleep", "화면 잠그기", "delay").await;
        }
        if now.lid.is_none() {
            lid = None;
        } else if lid.is_none() {
            lid = hold(&login, "handle-lid-switch", "뚜껑 설정", "block").await;
        }
        tokio::select! {
            changed = plan.changed() => if changed.is_err() {
                return Ok(());
            },
            signal = naps.next() => {
                let Some(signal) = signal else { return Ok(()) };
                if signal.body().deserialize::<bool>()? {
                    if plan.borrow().guard {
                        lock_and_wait().await;
                        nap = None;
                        // Taken again only after waking up, or the system would wait once more.
                        let _ = timeout(Duration::from_secs(20), naps.next()).await;
                        let _ = out.send(Message::Rest(Msg::Woke)).await;
                        let _ = out.send(Message::Tick).await;
                    }
                } else {
                    let _ = out.send(Message::Rest(Msg::Woke)).await;
                }
            }
            change = lids.next() => {
                let Some(change) = change else { return Ok(()) };
                let now = change.get().await?;
                if closed.replace(now) != Some(now) {
                    let _ = out.send(Message::Rest(Msg::Lid(now))).await;
                }
            }
            signal = locks.next() => {
                if signal.is_none() {
                    return Ok(());
                }
                let _ = out.send(Message::Rest(Msg::Lock)).await;
            }
        }
    }
}

/// Tells when nobody has touched the keyboard or the mouse for the chosen times. Programs that
/// play a film can ask the compositor to keep quiet about it.
pub fn idle() -> impl Stream<Item = Message> {
    iced::stream::channel(8, async move |out| {
        let _ = thread::Builder::new().name("idle".into()).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            if let Ok(runtime) = runtime {
                runtime.block_on(async {
                    while !out.is_closed() {
                        if let Err(error) = count(out.clone()).await {
                            eprintln!("Cannot tell whether somebody is there ({error})");
                        }
                        sleep(Duration::from_secs(10)).await;
                    }
                });
            }
        });
    })
}
struct Counter(Sender<Message>);
async fn count(out: Sender<Message>) -> anyhow::Result<()> {
    let mut plan = PLAN.subscribe();
    // Nothing to count, no connection.
    while plan.borrow_and_update().times().is_empty() {
        plan.changed().await?;
    }
    let connection = wire::connect()?;
    let (globals, mut queue) = registry_queue_init::<Counter>(&connection)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
    let notifier: ExtIdleNotifierV1 = globals.bind(&qh, 1..=1, ())?;
    let wire = wire::Wire::new(&connection)?;
    let mut counter = Counter(out);
    let mut clocks: BTreeMap<What, (u32, ExtIdleNotificationV1)> = BTreeMap::new();
    loop {
        let times = plan.borrow_and_update().times();
        clocks.retain(|what, (minutes, clock)| {
            let stays = times.get(what) == Some(minutes);
            if !stays {
                clock.destroy();
                let _ = counter.0.try_send(Message::Rest(Msg::Idle(*what, false)));
            }
            stays
        });
        for (what, minutes) in times {
            clocks.entry(what).or_insert_with(|| {
                let length = minutes * unit();
                (
                    minutes,
                    notifier.get_idle_notification(length, &seat, &qh, what),
                )
            });
        }
        queue.dispatch_pending(&mut counter)?;
        tokio::select! {
            read = wire.read(&mut queue) => read?,
            changed = plan.changed() => changed?,
        }
    }
}
/// Milliseconds in a minute. Tests cannot wait that long.
fn unit() -> u32 {
    let quick = env::var("NIRI_DESKTOP_MINUTE").ok();
    quick.and_then(|ms| ms.parse().ok()).unwrap_or(60_000)
}
impl Dispatch<ExtIdleNotificationV1, What> for Counter {
    fn event(
        counter: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        what: &What,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let idle = matches!(event, ext_idle_notification_v1::Event::Idled);
        let _ = counter.0.try_send(Message::Rest(Msg::Idle(*what, idle)));
    }
}
impl Dispatch<WlRegistry, GlobalListContents> for Counter {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Counter: ignore WlSeat);
delegate_noop!(Counter: ignore ExtIdleNotifierV1);

/// A word in the corner, kept in the calendar like every other one.
pub fn warn(title: &str) {
    let words = "충전기를 연결해 주세요";
    ipc::spawn(
        "notify-send",
        &[
            "-u",
            "critical",
            "-a",
            "배터리",
            "-i",
            "battery-caution",
            title,
            words,
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nothing_happens_by_itself_until_it_is_chosen() {
        let plan = Plan::read(&json!({}));
        assert!(plan.times().is_empty() && plan.guard && plan.lid.is_none());
        let plan = Plan::read(
            &json!({"lock": 5, "sleep": -3, "dark": "x", "lid": "sleep", "lock_sleep": false}),
        );
        assert_eq!(plan.times(), [(What::Lock, 5)].into());
        assert!(!plan.guard && plan.lid == Some(Lid::Sleep));
    }
    #[test]
    fn somebody_far_away_is_not_cut_off() {
        let mut rest = Rest::new(true);
        for what in [What::Dark, What::Sleep, What::SleepPlugged] {
            assert_eq!(rest.update(Msg::Idle(what, true), false), Act::Nothing);
        }
        assert_eq!(rest.due(), Act::Nothing);
        assert_eq!(rest.update(Msg::Idle(What::Lock, true), false), Act::Lock);
        assert_eq!(
            rest.update(Msg::Checked(Power::Sleep, Some(Obstacle::Far)), false),
            Act::Nothing
        );
        assert!(rest.question.is_some());
        assert_eq!(rest.update(Msg::Answer(false), false), Act::Nothing);
        assert!(rest.question.is_none());
        // An answer to a question that is gone already.
        assert_eq!(rest.update(Msg::Answer(true), false), Act::Nothing);
    }
    #[test]
    fn only_an_obstacle_that_was_shown_is_overruled() {
        let mut rest = Rest::new(false);
        for (obstacle, force) in [
            (Obstacle::Far, false),
            (Obstacle::Blocked("x".into()), true),
        ] {
            rest.update(Msg::Checked(Power::Off, Some(obstacle)), false);
            let act = rest.update(Msg::Answer(true), false);
            assert_eq!(act, Act::Power(Power::Off, force));
        }
    }
    #[test]
    fn a_question_is_answered_from_the_keyboard() {
        let mut rest = Rest::new(false);
        assert_eq!(rest.key(Named::Enter), None);
        rest.update(
            Msg::Checked(Power::Off, Some(Obstacle::Blocked("x".into()))),
            false,
        );
        assert!(rest.unread(), "nobody has read it yet");
        // Enter alone never does what something speaks against.
        assert_eq!(rest.key(Named::Enter), Some(false));
        let mut ring = |key| {
            assert_eq!(rest.key(key), None);
            rest.focus
        };
        assert_eq!(ring(Named::Tab), Some(false));
        assert_eq!(ring(Named::ArrowRight), Some(true));
        assert_eq!(ring(Named::Tab), Some(false));
        assert_eq!(ring(Named::ArrowLeft), Some(true));
        assert_eq!(rest.key(Named::Enter), Some(true));
        // With a single button there is nothing to choose.
        rest.update(Msg::Failed(Power::Off, "x".into()), false);
        assert_eq!(rest.focus, None);
        rest.key(Named::Tab);
        rest.key(Named::Tab);
        assert_eq!(rest.key(Named::Space), Some(false));
    }
    #[test]
    fn stays_awake_when_told_so() {
        let mut rest = Rest::new(false);
        rest.update(Msg::Awake(true), false);
        for what in [What::Dark, What::Lock, What::Sleep, What::SleepPlugged] {
            assert_eq!(rest.update(Msg::Idle(what, true), false), Act::Nothing);
        }
        // A program or the user may still ask for it.
        assert_eq!(rest.update(Msg::Lock, false), Act::Lock);
        rest.update(Msg::Awake(false), false);
        assert_eq!(rest.due(), Act::Check);
        assert_eq!(rest.due(), Act::Nothing, "not every three seconds");
    }
    #[test]
    fn finds_who_keeps_the_computer_awake() {
        let one = |what: &str, who: &str, why: &str, mode: &str| {
            let s = str::to_owned;
            (s(what), s(who), s(why), s(mode), 0, 1)
        };
        let harmless = [
            one("sleep", "NetworkManager", "turn off networks", "delay"),
            one("handle-power-key", "niri", "Power key handling", "block"),
        ];
        assert_eq!(blocker(&harmless, &["sleep"]), None);
        let gdm = one(
            "idle:sleep",
            "root",
            "Remote sessions would die on suspend",
            "block",
        );
        assert!(blocker(&[gdm], &["sleep"]).unwrap().contains("원격 접속"));
        let says = |who, why| blocker(&[one("shutdown:sleep", who, why, "block")], &["sleep"]);
        let apt = says("APT", "APT is installing or removing packages");
        assert_eq!(apt.unwrap(), "업데이트를 설치하고 있습니다");
        let player = says("Player", "Playing a film");
        assert_eq!(player.unwrap(), "Player에서 막고 있습니다");
        assert_eq!(says("녹화", "녹화 중").unwrap(), "녹화: 녹화 중");
    }
    #[test]
    fn warns_once_for_each_step() {
        let mut rest = Rest::new(false);
        let mut at = |charge, plugged| rest.charge(Some((charge, plugged)));
        assert_eq!(at(16, false), None);
        assert!(at(15, false).is_some());
        assert_eq!(at(14, false), None);
        assert!(at(5, false).is_some());
        assert_eq!(at(4, false), None);
        assert_eq!(at(6, true), None);
        assert!(at(6, false).is_some());
    }
}
