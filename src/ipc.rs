use crate::Message;
use iced::{
    Subscription,
    futures::{SinkExt, Stream},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, io,
    path::PathBuf,
    sync::{LazyLock, mpsc::Sender},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

pub fn run(cmd: &str, args: &[&str]) -> String {
    std::process::Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}
pub fn spawn(cmd: &str, args: &[&str]) {
    let Ok(mut child) = std::process::Command::new(cmd).args(args).spawn() else {
        return;
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}
/// A program that reports changes for as long as the shell runs. It ends with the shell even
/// when that is killed; otherwise each restart would leave one behind.
pub fn watcher(cmd: &str, args: &[&str]) -> io::Result<tokio::process::Child> {
    unsafe extern "C" {
        fn prctl(option: i32, ...) -> i32;
    }
    const PR_SET_PDEATHSIG: i32 = 1;
    const SIGTERM: std::ffi::c_ulong = 15;
    let mut watcher = tokio::process::Command::new(cmd);
    watcher
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    // SAFETY: a single system call, which is allowed between fork and exec.
    unsafe {
        watcher.pre_exec(|| {
            prctl(PR_SET_PDEATHSIG, SIGTERM);
            Ok(())
        });
    }
    watcher.spawn()
}
/// Moves a file that cannot be read out of the way, so that its content is not lost.
pub fn set_aside(file: &std::path::Path) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let free = [format!("{name}.bad")]
        .into_iter()
        .chain((2..100).map(|n| format!("{name}.bad{n}")))
        .map(|name| file.with_file_name(name))
        .find(|path| path.symlink_metadata().is_err());
    !file.is_symlink() && free.is_some_and(|free| std::fs::rename(file, free).is_ok())
}
pub fn config() -> PathBuf {
    dirs::config_dir().expect("config path").join("niri")
}
pub fn read(name: &str) -> Value {
    std::fs::read(config().join(name))
        .ok()
        .and_then(|s| serde_json::from_slice(&s).ok())
        .unwrap_or_default()
}
pub fn store(name: &str, bytes: &[u8]) -> io::Result<()> {
    let target = config().join(name);
    std::fs::create_dir_all(target.parent().unwrap())?;
    let tmp = target.with_extension(format!("new.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, target)
}
/// The same, for small notes written while a panel opens: a busy disk can take a second, and
/// nothing would move on screen meanwhile. One thread writes them in order.
pub fn store_later(name: &'static str, bytes: Vec<u8>) {
    type Note = (&'static str, Vec<u8>);
    static WRITER: LazyLock<Sender<Note>> = LazyLock::new(|| {
        let (send, notes) = std::sync::mpsc::channel::<Note>();
        std::thread::spawn(move || {
            for (name, bytes) in notes {
                let _ = store(name, &bytes);
            }
        });
        send
    });
    let _ = WRITER.send((name, bytes));
}
pub fn socket() -> anyhow::Result<PathBuf> {
    let id = env::var("WAYLAND_DISPLAY")?;
    anyhow::ensure!(!id.contains('/'), "expected a Wayland socket name");
    Ok(PathBuf::from(
        env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| anyhow::anyhow!("missing runtime directory"))?,
    )
    .join(format!("niri-desktop-{id}.sock")))
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Space {
    pub id: u64,
    pub idx: u64,
    pub focused: bool,
    /// Shown on its monitor, even when another monitor has the focus.
    pub active: bool,
    pub output: String,
    /// An app there asks for attention.
    pub urgent: bool,
    /// Any window at all, named or not.
    pub used: bool,
    /// Each app once, in the order they were opened.
    pub apps: Vec<String>,
}
/// The window covering a whole monitor in front of the user.
#[derive(Clone, Debug, PartialEq)]
pub struct Full {
    pub output: String,
    pub window: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub name: String,
    pub size: (u32, u32),
    pub scale: f64,
}
struct Window {
    space: u64,
    app: String,
    pip: bool,
    floating: bool,
    tile: (f64, f64),
}
#[derive(Default)]
struct Model {
    spaces: Vec<Space>,
    windows: BTreeMap<u64, Window>,
    active: Option<u64>,
    /// The window each workspace would give the keyboard to.
    front: BTreeMap<u64, u64>,
    /// Videos already floated once. Tiling one by hand afterwards is the user's choice.
    floated: BTreeSet<u64>,
}
/// Different names of one app, so it shows a single icon.
pub fn canonical(app: &str) -> &str {
    let app = app.strip_suffix(".desktop").unwrap_or(app);
    match app.to_lowercase().as_str() {
        "chrome" | "google-chrome-stable" | "com.google.chrome" => "google-chrome",
        "ghostty" => "com.mitchellh.ghostty",
        "firecrab" => "firecrab-desktop",
        _ => app,
    }
}
fn tile(layout: &Value) -> (f64, f64) {
    let size = &layout["tile_size"];
    (
        size[0].as_f64().unwrap_or_default(),
        size[1].as_f64().unwrap_or_default(),
    )
}
fn pip(app: &str, title: &str) -> bool {
    matches!(
        app.to_lowercase().as_str(),
        "" | "google-chrome"
            | "google-chrome-stable"
            | "chromium"
            | "chromium-browser"
            | "org.chromium.chromium"
            | "com.google.chrome"
            | "firefox"
            | "org.mozilla.firefox"
    ) && matches!(
        title.to_lowercase().replace('-', " ").as_str(),
        "picture in picture" | "pip 모드" | "화면 속 화면"
    )
}
impl Model {
    fn window(&mut self, w: &Value) {
        let Some(id) = w["id"].as_u64() else { return };
        let mut app = w["app_id"].as_str().unwrap_or_default().to_string();
        let pip = pip(&app, w["title"].as_str().unwrap_or_default());
        if app.is_empty() && pip {
            app = "google-chrome".into()
        }
        self.windows.insert(
            id,
            Window {
                space: w["workspace_id"].as_u64().unwrap_or_default(),
                app,
                pip,
                floating: w["is_floating"] == true,
                tile: tile(&w["layout"]),
            },
        );
    }
    fn forget(&mut self, id: u64) {
        self.windows.remove(&id);
        self.floated.remove(&id);
    }
    fn accept(&mut self, v: &Value) -> bool {
        if let Some(ws) = v["WorkspacesChanged"]["workspaces"].as_array() {
            self.spaces = ws
                .iter()
                .map(|w| Space {
                    id: w["id"].as_u64().unwrap_or_default(),
                    idx: w["idx"].as_u64().unwrap_or_default(),
                    focused: w["is_focused"] == true,
                    active: w["is_active"] == true,
                    output: w["output"].as_str().unwrap_or_default().into(),
                    urgent: w["is_urgent"] == true,
                    ..Default::default()
                })
                .collect();
            self.front = ws
                .iter()
                .filter_map(|w| Some((w["id"].as_u64()?, w["active_window_id"].as_u64()?)))
                .collect();
            self.active = self.spaces.iter().find(|w| w.focused).map(|w| w.id);
            self.spaces.sort_by_key(|w| w.idx);
        } else if let Some(id) = v["WorkspaceActivated"]["id"].as_u64() {
            let output = self
                .spaces
                .iter()
                .find(|w| w.id == id)
                .map(|w| w.output.clone());
            let focused = v["WorkspaceActivated"]["focused"] == true;
            for w in &mut self.spaces {
                if Some(&w.output) == output.as_ref() {
                    w.active = w.id == id
                }
                if focused {
                    w.focused = w.id == id
                }
            }
            if focused {
                self.active = Some(id)
            }
        } else if let Some(id) = v["WorkspaceUrgencyChanged"]["id"].as_u64() {
            for w in self.spaces.iter_mut().filter(|w| w.id == id) {
                w.urgent = v["WorkspaceUrgencyChanged"]["urgent"] == true
            }
        } else if let Some(id) = v["WorkspaceActiveWindowChanged"]["workspace_id"].as_u64() {
            match v["WorkspaceActiveWindowChanged"]["active_window_id"].as_u64() {
                Some(window) => self.front.insert(id, window),
                None => self.front.remove(&id),
            };
        } else if let Some(ws) = v["WindowsChanged"]["windows"].as_array() {
            self.windows.clear();
            self.floated.clear();
            for w in ws {
                self.window(w)
            }
        } else if let Some(w) = v["WindowOpenedOrChanged"].get("window") {
            self.window(w);
        } else if let Some(changes) = v["WindowLayoutsChanged"]["changes"].as_array() {
            for change in changes {
                if let Some(w) = change[0].as_u64().and_then(|id| self.windows.get_mut(&id)) {
                    w.tile = tile(&change[1])
                }
            }
        } else if let Some(id) = v["WindowClosed"]["id"].as_u64() {
            self.forget(id);
        } else {
            return false;
        }
        true
    }
    fn actions(&mut self) -> Vec<Value> {
        let mut actions = vec![];
        for (&id, w) in self.windows.iter_mut() {
            if !w.pip {
                self.floated.remove(&id);
                continue;
            }
            if self.floated.insert(id) && !w.floating {
                actions.push(json!({"MoveWindowToFloating":{"id":id}}));
            }
            if let Some(active) = self.active
                && active != w.space
            {
                actions.push(json!({"MoveWindowToWorkspace":{"window_id":id,"reference":{"Id":active},"focus":false}}));
                // niri confirms with a window event; until then do not ask again.
                w.space = active;
            }
        }
        actions
    }
    fn visible(&self) -> Vec<Space> {
        let mut ws = self.spaces.clone();
        for w in self.windows.values() {
            // While the mouse holds a window it is on no workspace. It is in front of the user.
            let at = ws.iter().position(|s| s.id == w.space);
            let Some(at) = at.or_else(|| ws.iter().position(|s| s.focused)) else {
                continue;
            };
            let space = &mut ws[at];
            space.used = true;
            let app = canonical(&w.app);
            if !space.apps.iter().any(|a| a.eq_ignore_ascii_case(app)) {
                space.apps.push(app.to_owned());
            }
        }
        ws
    }
    /// niri has no full-screen flag: the front window is as large as its monitor.
    fn full(&self, outputs: &[Output]) -> Option<Full> {
        let space = self.spaces.iter().find(|s| s.focused)?;
        let id = *self.front.get(&space.id)?;
        let window = self.windows.get(&id)?;
        let screen = outputs.iter().find(|o| o.name == space.output)?.size;
        let covers = |tile: f64, screen: u32| (-0.01..2.).contains(&(tile - f64::from(screen)));
        (covers(window.tile.0, screen.0) && covers(window.tile.1, screen.1)).then(|| Full {
            output: space.output.clone(),
            window: id,
        })
    }
}
async fn niri(request: Value) -> io::Result<BufReader<UnixStream>> {
    let mut sock =
        UnixStream::connect(env::var_os("NIRI_SOCKET").ok_or(io::ErrorKind::NotFound)?).await?;
    sock.write_all(format!("{request}\n").as_bytes()).await?;
    Ok(BufReader::new(sock))
}
async fn action_raw(a: Value) -> io::Result<()> {
    let mut s = niri(json!({"Action":a})).await?;
    s.read_line(&mut String::new()).await?;
    Ok(())
}
pub fn outputs_from(all: &Value) -> Vec<Output> {
    let mut found: Vec<_> = all
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, o)| {
            let o = &o["logical"];
            Some(Output {
                name: name.clone(),
                size: (o["width"].as_u64()? as u32, o["height"].as_u64()? as u32),
                scale: o["scale"].as_f64().unwrap_or(1.),
            })
        })
        .filter(|o| o.size.0 > 0 && o.size.1 > 0)
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}
async fn ask_outputs() -> io::Result<Vec<Output>> {
    let mut line = String::new();
    niri(json!("Outputs")).await?.read_line(&mut line).await?;
    let reply: Value = serde_json::from_str(&line)?;
    Ok(outputs_from(&reply["Ok"]["Outputs"]))
}
pub fn outputs() -> iced::Task<Message> {
    iced::Task::perform(ask_outputs(), |found| match found {
        Ok(found) => Message::Outputs(found),
        Err(_) => Message::Idle,
    })
}
pub fn action(a: Value) -> iced::Task<Message> {
    iced::Task::perform(action_raw(a), |_| Message::Idle)
}
fn stream() -> impl Stream<Item = Message> {
    iced::stream::channel(24, async move |mut out| {
        loop {
            if let Ok(socket) = niri(json!("EventStream")).await {
                let mut model = Model::default();
                let mut last = vec![];
                let mut outputs = ask_outputs().await.unwrap_or_default();
                let mut known = false;
                let mut monitors = String::new();
                let mut full = None;
                let mut lines = socket.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(value) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if value.get("ConfigLoaded").is_some() {
                        let _ = out.send(Message::Reload).await;
                    }
                    let window = &value["WindowOpenedOrChanged"]["window"];
                    if window["is_focused"] == true
                        && window["id"]
                            .as_u64()
                            .is_some_and(|id| !model.windows.contains_key(&id))
                    {
                        let _ = out.send(Message::NewWindow).await;
                    }
                    if !model.accept(&value) {
                        continue;
                    }
                    for a in model.actions() {
                        let _ = tokio::time::timeout(Duration::from_secs(1), action_raw(a)).await;
                    }
                    // niri announces no monitor changes; their workspaces give them away.
                    let named: String = model.spaces.iter().map(|w| &w.output[..]).collect();
                    let size = value.get("WindowLayoutsChanged").is_some();
                    if named != monitors || size {
                        monitors = named;
                        // No answer is not the same as no monitors.
                        if let Ok(found) = ask_outputs().await {
                            (outputs, known) = (found, true);
                        }
                        if (known || !outputs.is_empty())
                            && out.send(Message::Outputs(outputs.clone())).await.is_err()
                        {
                            return;
                        }
                    }
                    let now = model.full(&outputs);
                    if full != now {
                        full = now.clone();
                        let _ = out.send(Message::Full(now)).await;
                    }
                    let spaces = model.visible();
                    if last != spaces {
                        last = spaces.clone();
                        if out.send(Message::Spaces(spaces)).await.is_err() {
                            return;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}
fn commands() -> impl Stream<Item = Message> {
    iced::stream::channel(16, async move |mut out| {
        let Ok(path) = socket() else { return };
        let Ok(listener) = tokio::net::UnixDatagram::bind(&path) else {
            return;
        };
        let mut buf = [0u8; 128];
        while let Ok(n) = listener.recv(&mut buf).await {
            if out
                .send(Message::Command(
                    String::from_utf8_lossy(&buf[..n]).to_string(),
                ))
                .await
                .is_err()
            {
                break;
            }
        }
    })
}
fn changes() -> impl Stream<Item = Message> {
    iced::stream::channel(16, async move |mut out| {
        let mut digest = None;
        let mut tick = tokio::time::interval(Duration::from_millis(125));
        let path = config().join("settings.json");
        loop {
            tick.tick().await;
            let m = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            if digest != m {
                digest = m;
                if out.send(Message::Reload).await.is_err() {
                    break;
                }
            }
        }
    })
}
fn theme_events() -> impl Stream<Item = Message> {
    iced::stream::channel(5, async move |mut out| {
        let Ok(mut child) = watcher(
            "gsettings",
            &["monitor", "org.gnome.desktop.interface", "color-scheme"],
        ) else {
            return;
        };
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if out
                .send(Message::Light(!l.contains("prefer-dark")))
                .await
                .is_err()
            {
                break;
            }
        }
    })
}
pub fn subscription() -> Subscription<Message> {
    Subscription::batch([
        Subscription::run(stream),
        Subscription::run(commands),
        Subscription::run(changes),
        Subscription::run(theme_events),
    ])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moves_only_video_without_focus() {
        let mut m = Model::default();
        m.accept(&json!({"WindowsChanged":{"windows":[
          {"id":28,"app_id":"","title":"PIP 모드","is_floating":true,"workspace_id":1},
          {"id":60,"app_id":"editor","title":"Picture-in-Picture","workspace_id":1},
          {"id":4,"app_id":"google-chrome","title":"normal","workspace_id":1}
        ]}}));
        for id in [1, 2, 3] {
            m.accept(&json!({"WorkspaceActivated":{"id":id,"focused":true}}));
            if id == 1 {
                assert!(m.actions().is_empty())
            } else {
                assert_eq!(
                    m.actions(),
                    vec![
                        json!({"MoveWindowToWorkspace":{"window_id":28,"reference":{"Id":id},"focus":false}})
                    ]
                )
            }
        }
        m.accept(&json!({"WindowClosed":{"id":28}}));
        assert!(m.actions().is_empty());
    }
    #[test]
    fn a_video_is_floated_once() {
        let mut m = Model::default();
        let window = json!({"WindowOpenedOrChanged":{"window":
            {"id":5,"app_id":"firefox","title":"Picture-in-Picture","workspace_id":1,"is_floating":false}}});
        m.accept(&window);
        assert_eq!(m.actions(), vec![json!({"MoveWindowToFloating":{"id":5}})]);
        m.accept(&window);
        assert!(m.actions().is_empty());
    }
    #[test]
    fn one_icon_per_app_in_opening_order() {
        let mut m = Model::default();
        m.accept(
            &json!({"WorkspacesChanged":{"workspaces":[{"id":44,"idx":1,"is_focused":true}]}}),
        );
        assert!(!m.visible()[0].used);
        for (id, app) in [
            (3, "zed"),
            (4, "google-chrome"),
            (5, "com.google.Chrome"),
            (6, "zed"),
        ] {
            m.window(&json!({"id":id,"app_id":app,"workspace_id":44}));
        }
        assert_eq!(m.visible()[0].apps, ["zed", "google-chrome"]);
    }
    #[test]
    fn notices_full_screen_and_urgency() {
        let mut m = Model::default();
        m.accept(&json!({"WorkspacesChanged":{"workspaces":[
            {"id":1,"idx":1,"is_focused":true,"is_active":true,"output":"A","active_window_id":7},
            {"id":2,"idx":2,"output":"A"}]}}));
        m.window(
            &json!({"id":7,"app_id":"x","workspace_id":1,"layout":{"tile_size":[800.0,600.0]}}),
        );
        let screen = [Output {
            name: "A".into(),
            size: (1280, 800),
            scale: 1.5,
        }];
        assert_eq!(m.full(&screen), None);
        m.accept(&json!({"WindowLayoutsChanged":{"changes":[[7,{"tile_size":[1280.0,800.67]}]]}}));
        assert_eq!(m.full(&screen).unwrap().window, 7);
        m.accept(&json!({"WorkspaceUrgencyChanged":{"id":2,"urgent":true}}));
        assert!(m.visible()[1].urgent);
        m.accept(
            &json!({"WorkspaceActiveWindowChanged":{"workspace_id":1,"active_window_id":null}}),
        );
        assert_eq!(m.full(&screen), None);
    }
}
