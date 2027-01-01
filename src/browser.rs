//! Dark web pages. Many sites know only a light design. Chrome and its relatives can darken
//! them, but only for as long as they run and whatever the colour mode is. So the flag goes
//! into their desktop files in dark mode and comes out again in light mode.
use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::SystemTime,
};

const PROGRAMS: [&str; 20] = [
    "google-chrome",
    "google-chrome-stable",
    "google-chrome-beta",
    "google-chrome-unstable",
    "com.google.Chrome",
    "chromium",
    "chromium-browser",
    "org.chromium.Chromium",
    "brave",
    "brave-browser",
    "brave-browser-stable",
    "com.brave.Browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    "com.microsoft.Edge",
    "vivaldi",
    "vivaldi-stable",
    "com.vivaldi.Vivaldi",
    "naver-whale",
    "naver-whale-stable",
];
const SWITCH: &str = "--enable-features=";
const FEATURE: &str = "WebContentsForceDark";
/// Stands in a file that exists only because of the flag.
const COPY: &str = "X-NiriDesktop-DarkPages=true";
/// Stands in a file of somebody else that was given the flag.
const ADDED: &str = "X-NiriDesktop-DarkPages=added";
/// Stands in a copy, before a sum of all the rest.
const SUM: &str = "X-NiriDesktop-Sum=";

/// A command with the flag or without it, or `None` for another kind of program.
fn command(line: &str, on: bool) -> Option<String> {
    let mut words: Vec<String> = line.split(' ').map(str::to_owned).collect();
    let program = words.iter().position(|word| {
        let word = word.trim_matches('"');
        // Not "--command=/app/bin/chromium": what follows is still for flatpak.
        !word.starts_with('-') && PROGRAMS.contains(&word.rsplit('/').next().unwrap_or(word))
    })?;
    let features = words.iter().position(|word| word.starts_with(SWITCH));
    match features {
        // Chrome listens only to the last of these switches, so there must not be two.
        Some(at) => {
            let mut list: Vec<&str> = words[at][SWITCH.len()..]
                .split(',')
                .filter(|name| !name.is_empty() && *name != FEATURE)
                .collect();
            if on {
                list.push(FEATURE);
            }
            if list.is_empty() {
                words.remove(at);
            } else {
                words[at] = format!("{SWITCH}{}", list.join(","));
            }
        }
        None if on => words.insert(program + 1, format!("{SWITCH}{FEATURE}")),
        None => {}
    }
    Some(words.join(" "))
}
/// The same for a whole desktop file with all its actions.
fn entry(source: &str, on: bool) -> Option<String> {
    let mut ours = false;
    let mut out = String::with_capacity(source.len() + 200);
    for line in source.split_inclusive('\n') {
        let (text, end) = line.split_at(line.trim_end_matches(['\r', '\n']).len());
        match text
            .strip_prefix("Exec=")
            .and_then(|exec| command(exec, on))
        {
            Some(exec) => {
                ours = true;
                out.push_str("Exec=");
                out.push_str(&exec);
            }
            None => out.push_str(text),
        }
        out.push_str(end);
    }
    ours.then_some(out)
}
fn has(source: &str, mark: &str) -> bool {
    source.lines().any(|line| line == mark)
}
fn marked(source: &str, mark: &str) -> String {
    source.replacen("[Desktop Entry]", &format!("[Desktop Entry]\n{mark}"), 1)
}
fn sum(text: &str) -> String {
    let add = |sum: u64, byte| (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    format!("{SUM}{:x}", text.bytes().fold(0xcbf2_9ce4_8422_2325, add))
}
/// A copy that the user has changed since is theirs from now on.
fn adopted(source: &str) -> Option<String> {
    let line = source.lines().find(|line| line.starts_with(SUM))?;
    let rest = source.replacen(&format!("\n{line}"), "", 1);
    (has(source, COPY) && sum(&rest) != line).then(|| rest.replacen(COPY, ADDED, 1))
}
fn files(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|file| file.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "desktop"))
        .filter_map(|path| Some((path.clone(), fs::read_to_string(path).ok()?)))
        .collect();
    found.sort();
    found
}
fn replace(path: &Path, contents: &str) -> Result<()> {
    let part = path.with_extension(format!("part.{}", std::process::id()));
    let done = fs::write(&part, contents)
        // Web apps keep their files to themselves.
        .and_then(|()| match path.metadata() {
            Ok(old) => fs::set_permissions(&part, old.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|()| fs::rename(&part, path));
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done.with_context(|| path.display().to_string())
}
/// `own` is the user's folder of desktop files, which goes before those of the system.
fn apply(own: &Path, system: &[PathBuf], on: bool) -> Result<()> {
    let name = |path: &Path| path.file_name().map(|name| name.to_owned());
    let mut seen = HashSet::new();
    for (path, mut source) in files(own) {
        if let Some(theirs) = adopted(&source) {
            replace(&path, &theirs)?;
            source = theirs;
        }
        if has(&source, COPY) {
            // Made anew from the original, which may have been updated or removed.
            if !on {
                fs::remove_file(&path)?;
            }
            continue;
        }
        seen.insert(name(&path));
        // A link leads to a file that somebody else looks after.
        if path.is_symlink() {
            continue;
        }
        // A flag that somebody else put there is not ours to take away.
        let wanted = match has(&source, ADDED) {
            false if on && !source.contains(FEATURE) => {
                entry(&source, true).map(|wanted| marked(&wanted, ADDED))
            }
            true if !on => {
                entry(&source, false).map(|wanted| wanted.replacen(&format!("\n{ADDED}"), "", 1))
            }
            _ => None,
        };
        if let Some(wanted) = wanted {
            replace(&path, &wanted)?;
        }
    }
    if !on {
        return Ok(());
    }
    let mut made = HashSet::new();
    for (path, source) in system.iter().flat_map(|dir| files(dir)) {
        if !seen.insert(name(&path)) {
            continue;
        }
        let Some(wanted) = entry(&source, true) else {
            continue;
        };
        let wanted = marked(&wanted, COPY);
        let wanted = marked(&wanted, &sum(&wanted));
        let copy = own.join(path.file_name().unwrap_or_default());
        match fs::read_to_string(&copy) {
            Ok(old) if old == wanted => {}
            // Somebody's file or link that cannot be read.
            Err(_) if copy.symlink_metadata().is_ok() => continue,
            _ => {
                fs::create_dir_all(own)?;
                replace(&copy, &wanted)?;
            }
        }
        made.insert(name(&path));
    }
    for (path, source) in files(own) {
        if has(&source, COPY) && !made.contains(&name(&path)) {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
fn folders() -> Option<(PathBuf, Vec<PathBuf>)> {
    let mut all = crate::dock::data_dirs()
        .into_iter()
        .map(|dir| dir.join("applications"));
    Some((all.next()?, all.collect()))
}
/// Whether there is a browser that can do it.
pub fn found() -> bool {
    folders().is_some_and(|(own, system)| {
        [own]
            .iter()
            .chain(&system)
            .flat_map(|dir| files(dir))
            .any(|(_, source)| entry(&source, true).is_some())
    })
}
/// In the background, and only if the mode or one of the folders is different from the last time.
pub fn darken(on: bool) {
    static LAST: Mutex<Option<(bool, Vec<Option<SystemTime>>)>> = Mutex::new(None);
    thread::spawn(move || {
        let Some((own, system)) = folders() else {
            return;
        };
        let now = || {
            let changed = |dir: &PathBuf| dir.metadata().and_then(|dir| dir.modified()).ok();
            Some((on, [&own].into_iter().chain(&system).map(changed).collect()))
        };
        let mut last = LAST.lock().unwrap();
        if *last == now() {
            return;
        }
        if let Err(error) = apply(&own, &system, on) {
            eprintln!("Web pages do not follow the colour mode ({error:#})");
        }
        *last = now();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    const CHROME: &str = "[Desktop Entry]\nName=Google Chrome\nExec=/usr/bin/google-chrome-stable %U\n\
                          [Desktop Action new]\nExec=/usr/bin/google-chrome-stable --incognito\n";

    #[test]
    fn adds_the_flag_once_and_takes_only_that_away() {
        for (off, on) in [
            (
                "/usr/bin/google-chrome-stable %U",
                "/usr/bin/google-chrome-stable --enable-features=WebContentsForceDark %U",
            ),
            (
                "env BAMF_DESKTOP_FILE_HINT=/a/chromium_chromium.desktop /snap/bin/chromium %U",
                "env BAMF_DESKTOP_FILE_HINT=/a/chromium_chromium.desktop /snap/bin/chromium --enable-features=WebContentsForceDark %U",
            ),
            (
                "flatpak run --command=/app/bin/chrome com.google.Chrome @@u %U @@",
                "flatpak run --command=/app/bin/chrome com.google.Chrome --enable-features=WebContentsForceDark @@u %U @@",
            ),
            (
                "/usr/bin/flatpak run --command=/app/bin/chromium --file-forwarding org.chromium.Chromium @@u %U @@",
                "/usr/bin/flatpak run --command=/app/bin/chromium --file-forwarding org.chromium.Chromium --enable-features=WebContentsForceDark @@u %U @@",
            ),
            (
                "\"/opt/google/chrome/google-chrome\" --enable-features=Vulkan --app-id=x",
                "\"/opt/google/chrome/google-chrome\" --enable-features=Vulkan,WebContentsForceDark --app-id=x",
            ),
        ] {
            assert_eq!(command(off, true).as_deref(), Some(on));
            assert_eq!(command(on, true).as_deref(), Some(on));
            assert_eq!(command(on, false).as_deref(), Some(off));
            assert_eq!(command(off, false).as_deref(), Some(off));
        }
        assert_eq!(command("/usr/bin/firefox %u", true), None);
        assert_eq!(command("xdg-open https://a/b/chrome", true), None);
    }
    #[test]
    fn files_of_others_are_given_back_as_they_were() {
        let root = std::env::temp_dir().join(format!("niri-browser-{}", std::process::id()));
        let (own, system) = (root.join("own"), root.join("system"));
        fs::create_dir_all(&own).unwrap();
        fs::create_dir_all(&system).unwrap();
        let app = "[Desktop Entry]\nExec=/opt/google/chrome/google-chrome --app-id=x\n";
        let firefox = "[Desktop Entry]\nExec=firefox %u\n";
        fs::write(own.join("web-app.desktop"), app).unwrap();
        fs::write(own.join("firefox.desktop"), firefox).unwrap();
        let theirs = "[Desktop Entry]\nExec=chromium --enable-features=WebContentsForceDark\n";
        fs::write(own.join("theirs.desktop"), theirs).unwrap();
        fs::write(system.join("google-chrome.desktop"), CHROME).unwrap();
        let read = |name: &str| fs::read_to_string(own.join(name));
        for _ in 0..2 {
            apply(&own, &[system.clone()], true).unwrap();
            let copy = read("google-chrome.desktop").unwrap();
            assert_eq!(copy.matches(FEATURE).count(), 2);
            assert!(copy.contains(COPY) && read("web-app.desktop").unwrap().contains(FEATURE));
        }
        // An update of the browser comes through, and its removal too.
        let newer = CHROME.replace("Google Chrome", "Chrome 200");
        fs::write(system.join("google-chrome.desktop"), newer).unwrap();
        apply(&own, &[system.clone()], true).unwrap();
        assert!(
            read("google-chrome.desktop")
                .unwrap()
                .contains("Chrome 200")
        );
        fs::remove_file(system.join("google-chrome.desktop")).unwrap();
        apply(&own, &[system.clone()], true).unwrap();
        assert!(read("google-chrome.desktop").is_err());
        fs::write(system.join("google-chrome.desktop"), CHROME).unwrap();
        apply(&own, &[system.clone()], true).unwrap();
        apply(&own, &[system.clone()], false).unwrap();
        assert!(read("google-chrome.desktop").is_err());
        assert_eq!(read("web-app.desktop").unwrap(), app);
        assert_eq!(read("firefox.desktop").unwrap(), firefox);
        assert_eq!(read("theirs.desktop").unwrap(), theirs);
        assert_eq!(fs::read_dir(&own).unwrap().count(), 3);
        fs::remove_dir_all(root).unwrap();
    }
}
