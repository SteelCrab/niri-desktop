//! Fresh per-user installs only. The executable contains the configuration,
//! so installation does not depend on a checkout or the working directory.
use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, File},
    io::{self, ErrorKind, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const BINARY: &str = ".local/bin/niri-desktop";
macro_rules! configs {
    ($($name:literal),+ $(,)?) => {
        [$(($name, include_str!(concat!("../config/", $name)))),+]
    };
}

const CONFIGS: [(&str, &str); 8] = configs![
    "niri/config.kdl",
    "niri/native.kdl",
    "niri/hotkeys-ko.kdl",
    "niri/pip.kdl",
    "niri/theme/colors.kdl",
    "niri/theme/mako",
    "mako/config",
    "swaylock/config",
];

pub fn install(dry_run: bool) -> Result<()> {
    ensure!(
        dry_run || fs::metadata("/proc/self")?.uid() != 0,
        "Run the installer as your desktop user without sudo."
    );
    let home = dirs::home_dir().context("Cannot find the home directory")?;
    install_into(&home, &env::current_exe()?, dry_run)?;
    if !dry_run {
        println!("Installed niri-desktop. Select niri at the next login.");
    }
    Ok(())
}

// Desktop entries apply string escapes, then Exec quoting and field codes.
// Neither a shell nor an environment variable expansion is involved.
fn quoted_executable(path: &Path) -> Result<String> {
    let path = path.to_str().context("The home path must be UTF-8")?;
    ensure!(
        !path.chars().any(char::is_control),
        "Control characters in home path"
    );
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '$' | '\x60' | '\\' => quoted.push('\\'),
            '%' => quoted.push('%'),
            _ => (),
        }
        quoted.push(c);
    }
    quoted.push('"');
    Ok(quoted.replace('\\', "\\\\"))
}

/// Application list entries: action, icon, and everything they can be found by.
const LAUNCHERS: [(&str, &str, &str); 2] = [
    (
        "settings",
        "preferences-system",
        "Name=Settings
Name[ko]=설정
GenericName=Settings
GenericName[ko]=설정, 화면, 배율, 해상도
Comment=Display, windows, mouse, keyboard and default apps of the niri desktop
Comment[ko]=화면, 창, 마우스, 키보드, 기본 앱
Keywords=settings;preferences;display;scale;설정;환경설정;화면;배율;해상도;마우스;키보드;기본 앱;",
    ),
    (
        "wallpaper",
        "preferences-desktop-wallpaper",
        "Name=Wallpaper and Theme
Name[ko]=꾸미기
GenericName=Wallpaper
GenericName[ko]=배경화면, 바탕화면, 테마
Comment=Choose a picture for the niri desktop and adjust it
Comment[ko]=niri의 배경화면과 테마
Keywords=theme;테마;wallpaper;background;desktop;배경;바탕화면;배경화면;",
    ),
];

fn launchers(executable: &str) -> [(&'static str, String); 2] {
    LAUNCHERS.map(|(action, icon, words)| {
        (
            action,
            format!(
                "[Desktop Entry]\nType=Application\n{words}\nExec={executable} {action}\n\
                 Icon={icon}\nCategories=Settings;\nOnlyShowIn=niri;\n"
            ),
        )
    })
}

#[derive(Default)]
struct Transaction {
    files: Vec<(PathBuf, File)>,
    directories: Vec<PathBuf>,
    complete: bool,
}

impl Transaction {
    fn ensure_dir(&mut self, dir: &Path) -> Result<()> {
        if dir.is_dir() {
            return Ok(());
        }
        if let Some(parent) = dir.parent() {
            self.ensure_dir(parent)?;
        }
        fs::create_dir(dir)?;
        self.directories.push(dir.to_owned());
        Ok(())
    }

    fn write(&mut self, path: &Path, source: &mut impl io::Read, mode: u32) -> Result<()> {
        self.ensure_dir(path.parent().context("Missing destination directory")?)?;
        // A target can appear between the preflight check and this open.
        let file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        self.files.push((path.to_owned(), file));
        let (_, output) = self.files.last_mut().unwrap();
        io::copy(source, output)?;
        output.flush()?;
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        output.sync_all()?;
        Ok(())
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        for (file, created) in self.files.iter().rev() {
            // Don't delete another application's replacement during rollback.
            let (Ok(before), Ok(now)) = (created.metadata(), file.symlink_metadata()) else {
                continue;
            };
            if (before.dev(), before.ino()) != (now.dev(), now.ino()) {
                continue;
            }
            if let Err(error) = fs::remove_file(file) {
                eprintln!(
                    "Could not remove {} during rollback ({error})",
                    file.display()
                );
            }
        }
        for dir in self.directories.iter().rev() {
            // Only empty directories created by this transaction may be removed.
            let _ = fs::remove_dir(dir);
        }
    }
}

fn install_into(home: &Path, source: &Path, dry_run: bool) -> Result<()> {
    ensure!(
        home.is_absolute() && home.is_dir(),
        "Expected an existing absolute home directory"
    );
    let binary = home.join(BINARY);
    let entries = launchers(&quoted_executable(&binary)?);
    let files: Vec<_> = CONFIGS
        .iter()
        .map(|(name, data)| (home.join(".config").join(name), data.as_bytes()))
        .chain(entries.iter().map(|(action, data)| {
            (
                home.join(format!(".local/share/applications/niri-{action}.desktop")),
                data.as_bytes(),
            )
        }))
        .collect();
    let mut existing = vec![];
    for target in files.iter().map(|(path, _)| path).chain([&binary]) {
        if dry_run {
            println!("{}", target.display());
        }
        match target.symlink_metadata() {
            Ok(_) => existing.push(target.display().to_string()),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error).with_context(|| target.display().to_string()),
        }
    }
    ensure!(
        existing.is_empty(),
        "Existing files would conflict. Review them first.\n{}",
        existing.join("\n")
    );
    if dry_run {
        return Ok(());
    }

    let mut input = File::open(source).context("Cannot open the running executable")?;
    let mut transaction = Transaction::default();
    for (target, mut contents) in files {
        transaction
            .write(&target, &mut contents, 0o644)
            .with_context(|| format!("Cannot install {}", target.display()))?;
    }
    transaction
        .write(&binary, &mut input, 0o755)
        .with_context(|| format!("Cannot install {}", binary.display()))?;
    transaction.complete = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let home = env::temp_dir().join(format!(
                "desktop test % {}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&home).unwrap();
            fs::write(home.join("source"), b"\x7fELF\x00test").unwrap();
            Self(home)
        }

        fn install(&self, dry_run: bool) -> Result<()> {
            install_into(&self.0, &self.0.join("source"), dry_run)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn dry_run_and_fresh_install() {
        let home = Home::new();
        home.install(true).unwrap();
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        home.install(false).unwrap();
        let binary = home.0.join(BINARY);
        assert_eq!(fs::read(&binary).unwrap(), b"\x7fELF\x00test");
        assert_eq!(fs::metadata(&binary).unwrap().mode() & 0o777, 0o755);
        for (name, contents) in CONFIGS {
            let path = home.0.join(".config").join(name);
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        }
        for arg in ["settings", "wallpaper"] {
            let desktop = fs::read_to_string(
                home.0
                    .join(format!(".local/share/applications/niri-{arg}.desktop")),
            )
            .unwrap();
            assert!(desktop.contains(&format!(
                "Exec=\"{}\" {arg}\n",
                binary.display().to_string().replace('%', "%%")
            )));
        }
        let path = home.0.join(".config/niri/config.kdl");
        fs::write(&path, "// preserved").unwrap();
        assert!(home.install(true).is_err());
        assert!(home.install(false).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "// preserved");
    }

    #[test]
    fn launchers_can_be_found_by_everyday_words() {
        for ((_, entry), words) in launchers("x").iter().zip([
            ["preferences", "display", "scale", "해상도", "기본 앱"],
            ["theme", "background", "desktop", "바탕화면", "테마"],
        ]) {
            let keywords = entry
                .lines()
                .find_map(|l| l.strip_prefix("Keywords="))
                .unwrap();
            for word in words {
                assert!(keywords.split(';').any(|k| k == word), "{word}");
            }
            for key in ["Comment[ko]=", "GenericName[ko]=", "Name[ko]=", "Icon="] {
                assert_eq!(entry.lines().filter(|l| l.starts_with(key)).count(), 1);
            }
        }
    }

    #[test]
    fn broken_target_symlinks_are_conflicts() {
        let home = Home::new();
        fs::create_dir_all(home.0.join(".local/bin")).unwrap();
        symlink(home.0.join("absent"), home.0.join(BINARY)).unwrap();
        assert!(home.install(false).is_err());
        assert!(home.0.join(BINARY).is_symlink());
        assert!(!home.0.join(".config").exists());
        assert!(!home.0.join("absent").exists());
    }

    #[test]
    fn late_conflict_rolls_back_only_created_paths() {
        let home = Home::new();
        let path = home.0.join(".config/mako/config");
        let existing = home.0.join("source");
        {
            let mut transaction = Transaction::default();
            transaction
                .write(&path, &mut "config".as_bytes(), 0o644)
                .unwrap();
            assert!(
                transaction
                    .write(&existing, &mut "other".as_bytes(), 0o644)
                    .is_err()
            );
        }
        assert!(!home.0.join(".config").exists());
        assert_eq!(fs::read(existing).unwrap(), b"\x7fELF\x00test");
    }

    #[test]
    fn rollback_preserves_a_replacement() {
        let home = Home::new();
        let path = home.0.join(".config/niri/config.kdl");
        {
            let mut transaction = Transaction::default();
            transaction
                .write(&path, &mut "generated".as_bytes(), 0o644)
                .unwrap();
            let other = home.0.join("user-config");
            fs::write(&other, "// edited").unwrap();
            fs::rename(other, &path).unwrap();
        }
        assert_eq!(fs::read_to_string(path).unwrap(), "// edited");
    }

    #[test]
    fn desktop_exec_escapes_special_characters_without_a_shell() {
        let path = Path::new("/home/a $b\"c%e\\f");
        assert_eq!(
            quoted_executable(path).unwrap(),
            r#""/home/a \\$b\\"c%%e\\\\f""#
        );
        assert!(quoted_executable(Path::new("/home/unsafe\nname")).is_err());
    }
}
