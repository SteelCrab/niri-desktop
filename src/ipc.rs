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
    pub apps: BTreeSet<String>,
}
#[derive(Default)]
struct Model {
    spaces: Vec<Space>,
    windows: BTreeMap<u64, (u64, String, bool, bool)>,
    active: Option<u64>,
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
        let is_pip = pip(&app, w["title"].as_str().unwrap_or_default());
        if app.is_empty() && is_pip {
            app = "google-chrome".into()
        }
        self.windows.insert(
            id,
            (
                w["workspace_id"].as_u64().unwrap_or_default(),
                app,
                is_pip,
                w["is_floating"].as_bool().unwrap_or(false),
            ),
        );
    }
    fn accept(&mut self, v: &Value) -> bool {
        if let Some(ws) = v["WorkspacesChanged"]["workspaces"].as_array() {
            self.spaces = ws
                .iter()
                .map(|w| Space {
                    id: w["id"].as_u64().unwrap_or_default(),
                    idx: w["idx"].as_u64().unwrap_or_default(),
                    focused: w["is_focused"] == true,
                    apps: Default::default(),
                })
                .collect();
            self.active = self.spaces.iter().find(|w| w.focused).map(|w| w.id);
            self.spaces.sort_by_key(|w| w.idx);
        } else if v["WorkspaceActivated"]["focused"] == true {
            self.active = v["WorkspaceActivated"]["id"].as_u64();
            for w in &mut self.spaces {
                w.focused = Some(w.id) == self.active
            }
        } else if let Some(ws) = v["WindowsChanged"]["windows"].as_array() {
            self.windows.clear();
            for w in ws {
                self.window(w)
            }
        } else if let Some(w) = v["WindowOpenedOrChanged"].get("window") {
            self.window(w);
        } else if let Some(id) = v["WindowClosed"]["id"].as_u64() {
            self.windows.remove(&id);
        } else {
            return false;
        }
        true
    }
    fn actions(&self) -> Vec<Value> {
        let mut actions = vec![];
        for (&id, (space, _, picture, floating)) in &self.windows {
            if !picture {
                continue;
            }
            if !floating {
                actions.push(json!({"MoveWindowToFloating":{"id":id}}));
            }
            if let Some(active) = self.active
                && *space != active
            {
                actions.push(json!({"MoveWindowToWorkspace":{"window_id":id,"reference":{"Id":active},"focus":false}}));
            }
        }
        actions
    }
    fn visible(&self) -> Vec<Space> {
        let mut ws = self.spaces.clone();
        for (id, app, _, _) in self.windows.values() {
            if !app.is_empty()
                && let Some(w) = ws.iter_mut().find(|w| w.id == *id)
            {
                w.apps.insert(app.clone());
            }
        }
        ws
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
pub fn action(a: Value) -> iced::Task<Message> {
    iced::Task::perform(action_raw(a), |_| Message::Idle)
}
fn stream() -> impl Stream<Item = Message> {
    iced::stream::channel(24, async move |mut out| {
        loop {
            if let Ok(socket) = niri(json!("EventStream")).await {
                let mut model = Model::default();
                let mut last = vec![];
                let mut lines = socket.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(value) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if value.get("ConfigLoaded").is_some() {
                        let _ = out.send(Message::Reload).await;
                    }
                    if !model.accept(&value) {
                        continue;
                    }
                    for a in model.actions() {
                        let _ = tokio::time::timeout(Duration::from_secs(1), action_raw(a)).await;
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
        let Ok(mut child) = tokio::process::Command::new("gsettings")
            .args(["monitor", "org.gnome.desktop.interface", "color-scheme"])
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        else {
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
    fn deduplicates_icons() {
        let mut m = Model::default();
        m.accept(
            &json!({"WorkspacesChanged":{"workspaces":[{"id":44,"idx":1,"is_focused":true}]}}),
        );
        for id in [3, 4] {
            m.window(&json!({"id":id,"app_id":"editor","workspace_id":44}));
        }
        assert_eq!(m.visible()[0].apps.len(), 1);
    }
}
