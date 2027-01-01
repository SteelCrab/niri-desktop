//! Which installed apps open which kinds of files, as GIO would list them.
use super::{brief, run};
use std::{
    collections::{HashMap, HashSet},
    env, fmt, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

/// Glyph, name, and every type that a choice in this row applies to.
/// The first type decides which apps are offered.
pub(super) const KINDS: [(&str, &str, &[&str]); 7] = [
    (
        "\u{f059f}",
        "웹 브라우저",
        &[
            "x-scheme-handler/https",
            "x-scheme-handler/http",
            "text/html",
        ],
    ),
    ("\u{f0256}", "폴더", &["inode/directory"]),
    (
        "\u{f0976}",
        "사진",
        &["image/png", "image/jpeg", "image/webp", "image/gif"],
    ),
    (
        "\u{f0fcf}",
        "동영상",
        &["video/mp4", "video/x-matroska", "video/webm"],
    ),
    (
        "\u{f075a}",
        "음악",
        &["audio/mpeg", "audio/flac", "audio/ogg"],
    ),
    ("\u{f0226}", "PDF 문서", &["application/pdf"]),
    ("\u{f09ee}", "텍스트 파일", &["text/plain"]),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub(super) name: String,
    pub(super) id: String,
    /// Left out of menus, usually because it is another app's second launcher.
    quiet: bool,
}

impl fmt::Display for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&brief(&self.name, 36))
    }
}

#[derive(Default)]
pub(super) struct Choices {
    pub selected: Option<App>,
    pub apps: Vec<App>,
}

impl Choices {
    pub fn finish(&mut self) {
        if let Some(app) = &self.selected
            && !self.apps.contains(app)
        {
            self.apps.push(app.clone());
        }
        self.apps
            .sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        // A second launcher of the same app is one choice too many. The one in use stays.
        let chosen = self.selected.as_ref().map(|a| a.id.clone());
        let preferred = |a: &App| (chosen.as_ref() == Some(&a.id), !a.quiet);
        let all = self.apps.clone();
        self.apps.retain(|app| {
            !all.iter().any(|twin| {
                twin.name == app.name && twin.quiet != app.quiet && preferred(twin) > preferred(app)
            })
        });
        // Distinguish an OS package and a Flatpak with the same display name.
        for group in self.apps.chunk_by_mut(|a, b| a.name == b.name) {
            if group.len() > 1 {
                for app in group {
                    app.name = format!("{} ({})", app.name, app.id.trim_end_matches(".desktop"));
                    if self.selected.as_ref().is_some_and(|a| a.id == app.id) {
                        self.selected = Some(app.clone());
                    }
                }
            }
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Entry<'a> {
    pub name: &'a str,
    /// The name is already Korean.
    pub korean: bool,
    pub types: &'a str,
    /// NoDisplay: kept out of menus, yet it may still be somebody's default.
    pub quiet: bool,
    try_exec: Option<&'a str>,
    /// Ubuntu keeps translated names in language packs.
    domain: Option<&'a str>,
}

pub(super) fn desktop_entry(source: &str) -> Option<Entry<'_>> {
    let mut entry = Entry::default();
    let (mut korean, mut application, mut section) = (None, false, false);
    for line in source.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| section) else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Hidden" if value == "true" => return None,
            "NoDisplay" => entry.quiet = value == "true",
            "Name" => entry.name = value,
            "Name[ko]" | "Name[ko_KR]" => korean = Some(value),
            "Type" => application = value == "Application",
            "MimeType" => entry.types = value,
            "TryExec" => entry.try_exec = Some(value).filter(|v| !v.is_empty()),
            "X-Ubuntu-Gettext-Domain" => entry.domain = Some(value),
            _ => (),
        }
    }
    entry.korean = korean.is_some();
    entry.name = korean.unwrap_or(entry.name);
    (application && !entry.name.is_empty()).then_some(entry)
}

/// Associations made or withdrawn by hand. The first file to mention a pair decides.
#[derive(Default)]
pub(super) struct Links(HashMap<(String, String), bool>);

impl Links {
    pub fn read(&mut self, source: &str) {
        let mut verdict = None;
        for line in source.lines().map(str::trim) {
            if line.starts_with('[') {
                verdict = match line {
                    "[Added Associations]" => Some(true),
                    "[Removed Associations]" => Some(false),
                    _ => None,
                };
            } else if let (Some(verdict), Some((kind, ids))) = (verdict, line.split_once('=')) {
                for id in ids.split(';').map(str::trim).filter(|id| !id.is_empty()) {
                    self.0
                        .entry((kind.trim().into(), id.into()))
                        .or_insert(verdict);
                }
            }
        }
    }
    fn get(&self, kind: &str, id: &str) -> Option<bool> {
        self.0.get(&(kind.to_owned(), id.to_owned())).copied()
    }
    /// Is this app offered for the type?
    pub fn offers(&self, kind: &str, id: &str, entry: &Entry) -> bool {
        match self.get(kind, id) {
            Some(by_hand) => by_hand,
            None => !entry.quiet && entry.types.split(';').any(|t| t.trim() == kind),
        }
    }
}

/// An ID is the path below applications/ with its slashes turned into dashes.
pub(super) fn entries(dir: &Path, prefix: &str, depth: u8, found: &mut Vec<(String, PathBuf)>) {
    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = file.file_name().into_string() else {
            continue;
        };
        let (path, id) = (file.path(), format!("{prefix}{name}"));
        if id.ends_with(".desktop") {
            found.push((id, path));
        } else if depth > 0 && path.is_dir() {
            entries(&path, &format!("{id}-"), depth - 1, found);
        }
    }
}

fn runnable(program: &str) -> bool {
    let usable = |path: &Path| {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return usable(Path::new(program));
    }
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|p| usable(&p.join(program)))
}

fn translated(name: &str, domain: &str) -> Option<String> {
    let output = Command::new("gettext")
        .args(["-d", domain, name])
        .env("LANGUAGE", "ko")
        .output()
        .ok()?;
    String::from_utf8(output.stdout)
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// Slow: it reads every launcher and asks xdg-mime for the defaults.
pub(super) fn choices() -> Vec<Choices> {
    let asked = KINDS.map(|(_, _, types)| {
        thread::spawn(move || run("xdg-mime", &["query", "default", types[0]]))
    });
    let mut choices = asked.map(|asked| Choices {
        selected: asked
            .join()
            .ok()
            .and_then(Result::ok)
            .filter(|s| s.ends_with(".desktop"))
            .map(|id| App {
                name: id.trim_end_matches(".desktop").to_owned(),
                id,
                quiet: false,
            }),
        apps: vec![],
    });
    let system = env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let folders: Vec<_> = dirs::data_dir()
        .into_iter()
        .chain(env::split_paths(&system))
        .map(|d| d.join("applications"))
        .collect();
    let mut links = Links::default();
    for dir in dirs::config_dir().iter().chain(&folders) {
        if let Ok(source) = fs::read_to_string(dir.join("mimeapps.list")) {
            links.read(&source);
        }
    }
    let mut seen = HashSet::new();
    for folder in &folders {
        let mut found = vec![];
        entries(folder, "", 4, &mut found);
        for (id, path) in found {
            if id.starts_with('-') || !seen.insert(id.clone()) {
                continue;
            }
            let Ok(source) = fs::read_to_string(path) else {
                continue;
            };
            let Some(entry) = desktop_entry(&source).filter(|e| e.try_exec.is_none_or(runnable))
            else {
                continue;
            };
            let mut app = None;
            for ((_, _, kinds), options) in KINDS.iter().zip(&mut choices) {
                let selected = options.selected.as_ref().is_some_and(|a| a.id == id);
                if !selected && !links.offers(kinds[0], &id, &entry) {
                    continue;
                }
                let app = app.get_or_insert_with(|| App {
                    name: entry
                        .domain
                        .filter(|_| !entry.korean)
                        .and_then(|domain| translated(entry.name, domain))
                        .unwrap_or_else(|| entry.name.to_owned()),
                    id: id.clone(),
                    quiet: entry.quiet,
                });
                if selected {
                    options.selected = Some(app.clone());
                }
                options.apps.push(app.clone());
            }
        }
    }
    choices.iter_mut().for_each(Choices::finish);
    choices.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chrome(id: &str, quiet: bool) -> App {
        App {
            name: "Chrome".into(),
            id: id.into(),
            quiet,
        }
    }

    #[test]
    fn installed_packages_with_same_name_are_distinguishable() {
        let native = chrome("google-chrome.desktop", false);
        let other = chrome("com.google.Chrome.desktop", false);
        let mut options = Choices {
            selected: Some(native.clone()),
            apps: vec![native, other],
        };
        options.finish();
        assert_eq!(options.apps.len(), 2);
        assert_eq!(options.apps[0].name, "Chrome (com.google.Chrome)");
        assert_eq!(
            options.selected.as_ref().unwrap().name,
            "Chrome (google-chrome)"
        );
    }

    #[test]
    fn a_second_launcher_of_one_app_is_listed_once() {
        let shown = chrome("google-chrome.desktop", false);
        let quiet = chrome("com.google.Chrome.desktop", true);
        for (selected, left) in [
            (Some(&quiet), &quiet),
            (Some(&shown), &shown),
            (None, &shown),
        ] {
            let mut options = Choices {
                selected: selected.cloned(),
                apps: vec![shown.clone(), quiet.clone()],
            };
            options.finish();
            assert_eq!(options.apps, [left.clone()]);
            assert_eq!(options.selected.as_ref(), selected);
        }
    }

    #[test]
    fn desktop_choice_uses_korean_name_and_ignores_action_sections() {
        let source = "[Desktop Entry]\nName=Viewer\nName[ko]=사진 보기\nType=Application\nMimeType=image/png;image/jpeg;\n[Desktop Action Add]\nName[ko]=추가";
        let entry = desktop_entry(source).unwrap();
        assert_eq!(
            (entry.name, entry.types),
            ("사진 보기", "image/png;image/jpeg;")
        );
        assert!(
            desktop_entry("[Desktop Entry]\nName=App\nType=Application\nHidden=true").is_none()
        );
        assert!(desktop_entry("[Desktop Entry]\nName=Folder\nType=Directory").is_none());
    }

    #[test]
    fn quiet_launchers_keep_their_name_but_are_only_offered_by_hand() {
        let source = "[Desktop Entry]\nName=Google Chrome\nType=Application\nNoDisplay=true\nMimeType=image/png;";
        let entry = desktop_entry(source).unwrap();
        assert_eq!(entry.name, "Google Chrome");
        let mut links = Links::default();
        assert!(!links.offers("image/png", "chrome.desktop", &entry));
        links.read("[Added Associations]\nimage/png=chrome.desktop;\n");
        assert!(links.offers("image/png", "chrome.desktop", &entry));
    }

    #[test]
    fn the_users_associations_win_over_the_systems() {
        let mut links = Links::default();
        links.read(
            "[Default Applications]\ntext/plain=ignored.desktop\n\
             [Removed Associations]\ntext/plain=vim.desktop;\n\
             [Added Associations]\ntext/plain=zed.desktop;gone.desktop\n",
        );
        links.read("[Added Associations]\ntext/plain=vim.desktop;\n[Removed Associations]\ntext/plain=zed.desktop");
        let writer = Entry {
            name: "x",
            types: "text/plain;",
            ..Entry::default()
        };
        let other = Entry {
            types: "image/png",
            ..Entry::default()
        };
        assert!(!links.offers("text/plain", "vim.desktop", &writer));
        assert!(links.offers("text/plain", "zed.desktop", &other));
        assert!(links.offers("text/plain", "pad.desktop", &writer));
        assert!(!links.offers("text/plain", "ignored.desktop", &other));
    }

    #[test]
    fn launchers_in_subfolders_get_dashed_ids() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("kde/office")).unwrap();
        for name in [
            "a.desktop",
            "kde/b.desktop",
            "kde/office/c.desktop",
            "x.txt",
        ] {
            fs::write(root.path().join(name), "").unwrap();
        }
        let mut found = vec![];
        entries(root.path(), "", 4, &mut found);
        let mut ids: Vec<_> = found.into_iter().map(|(id, _)| id).collect();
        ids.sort();
        assert_eq!(ids, ["a.desktop", "kde-b.desktop", "kde-office-c.desktop"]);
    }
}
