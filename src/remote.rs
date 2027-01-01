//! The size of the desktop somebody sees over RDP. No panel shows it, so it may be any size
//! niri can set. niri-rdp reads what is kept here at the next login.
use anyhow::{Context, Result, ensure};
use std::{fmt, fs, io::Write, path::PathBuf};

/// What niri-rdp accepts.
const SMALLEST: (u32, u32) = (640, 480);
const LARGEST: (u32, u32) = (3840, 2400);
const SIZES: [(u32, u32); 12] = [
    (3840, 2400),
    (3840, 2160),
    (3440, 1440),
    (2880, 1800),
    (2560, 1600),
    (2560, 1440),
    (1920, 1200),
    (1920, 1080),
    (1680, 1050),
    (1440, 900),
    (1280, 800),
    (1280, 720),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    /// The size of the window on the other computer.
    pub fits: bool,
}
impl Size {
    fn read(words: &str) -> Option<Self> {
        let (width, height) = words.trim().split_once('x')?;
        let (width, height) = (width.parse().ok()?, height.parse().ok()?);
        let within = |v, low, high| (low..=high).contains(&v);
        (within(width, SMALLEST.0, LARGEST.0) && within(height, SMALLEST.1, LARGEST.1)).then_some(
            Self {
                width,
                height,
                fits: false,
            },
        )
    }
    pub fn is(&self, width: u32, height: u32) -> bool {
        (self.width, self.height) == (width, height)
    }
    /// niri-rdp asks for the same refresh rate.
    pub fn mode(&self) -> String {
        format!("{}x{}@60.015", self.width, self.height)
    }
}
impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.fits {
            f.write_str("맥 창에 맞춤  ")?;
        }
        write!(f, "{} × {}", self.width, self.height)
    }
}

/// How niri-rdp packs the pictures, from the next login on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    /// H.264 from the graphics card. Colours have half the resolution.
    Card,
    /// The same with all colours. Not every client can show it.
    Sharp,
    Processor,
}
impl Packing {
    fn word(self) -> &'static str {
        match self {
            Self::Card => "",
            Self::Sharp => "full",
            Self::Processor => "off",
        }
    }
}

pub struct Store(PathBuf);
impl Store {
    pub fn new() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        Self(home.join(".local/state/niri-settings"))
    }
    fn read(&self, name: &str) -> Option<Size> {
        Size::read(&fs::read_to_string(self.0.join(name)).ok()?)
    }
    /// The size to offer first. Before niri-rdp has written it down, the display still has it.
    pub fn window(&self, now: (u32, u32)) -> Size {
        let now = || Size::read(&format!("{}x{}", now.0, now.1));
        let known = self.read("client-size").or_else(now);
        Size {
            fits: true,
            ..known.unwrap_or(Size {
                width: 1920,
                height: 1080,
                fits: true,
            })
        }
    }
    pub fn sizes(&self, now: (u32, u32)) -> Vec<Size> {
        let window = self.window(now);
        let others = SIZES.map(|(width, height)| Size {
            width,
            height,
            fits: false,
        });
        std::iter::once(window)
            .chain(others.into_iter().filter(|s| !window.is(s.width, s.height)))
            .collect()
    }
    /// An older niri-rdp does not write the window's size down, and after a change the
    /// display no longer has it.
    pub fn note(&self, now: (u32, u32)) -> Result<()> {
        if self.read("client-size").is_none() {
            self.write("client-size", self.window(now))?;
        }
        Ok(())
    }
    /// Keep a size for the next login, or go back to the size of the window.
    pub fn keep(&self, size: Size) -> Result<()> {
        let path = self.0.join("remote-size");
        if size.fits {
            return match fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        self.write("remote-size", size)
    }
    fn write(&self, name: &str, size: Size) -> Result<()> {
        let words = format!("{}x{}", size.width, size.height);
        ensure!(Size::read(&words).is_some(), "사용할 수 없는 해상도입니다");
        self.save(name, &words)
            .context("해상도를 저장하지 못했습니다")
    }
    fn save(&self, name: &str, words: &str) -> Result<()> {
        fs::create_dir_all(&self.0)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        writeln!(file, "{words}")?;
        file.persist(self.0.join(name))?;
        Ok(())
    }
    fn has(&self, name: &str, word: &str) -> bool {
        fs::read_to_string(self.0.join(name)).is_ok_and(|text| text.trim() == word)
    }
    pub fn packing(&self) -> Packing {
        [Packing::Sharp, Packing::Processor]
            .into_iter()
            .find(|p| self.has("remote-video", p.word()))
            .unwrap_or(Packing::Card)
    }
    /// niri-rdp has seen that the client does not cope with what was chosen.
    pub fn refused(&self, packing: Packing) -> bool {
        match packing {
            Packing::Card => self.has("video-420", "broken"),
            Packing::Sharp => self.has("video-444", "broken"),
            Packing::Processor => false,
        }
    }
    /// Choosing one, also the same once more, gives it another chance.
    pub fn pack(&self, packing: Packing) -> Result<()> {
        for (kind, name) in [(Packing::Card, "video-420"), (Packing::Sharp, "video-444")] {
            if packing != Packing::Processor && self.refused(kind) {
                fs::remove_file(self.0.join(name))?;
            }
        }
        self.save("remote-video", packing.word())
            .context("저장하지 못했습니다")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_window_comes_first_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store(dir.path().join("state"));
        let all = store.sizes((2294, 1440));
        assert_eq!(all[0].to_string(), "맥 창에 맞춤  2294 × 1440");
        assert_eq!(all.len(), 13);
        // Once noted, the window's size is still offered after the display changed.
        store.note((2294, 1440)).unwrap();
        store.note((1280, 800)).unwrap();
        assert!(store.sizes((1280, 800))[0].is(2294, 1440));
        fs::write(store.0.join("client-size"), "1920x1200\n").unwrap();
        let all = store.sizes((1280, 800));
        assert!(all[0].fits && all[0].is(1920, 1200));
        assert_eq!(all.iter().filter(|s| s.is(1920, 1200)).count(), 1);
    }
    #[test]
    fn a_kept_size_survives_and_the_window_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store(dir.path().join("state"));
        let wide = store.sizes((2294, 1440))[2];
        store.keep(wide).unwrap();
        let saved = fs::read_to_string(store.0.join("remote-size")).unwrap();
        assert_eq!(saved, "3840x2160\n");
        assert_eq!(wide.mode(), "3840x2160@60.015");
        for _ in 0..2 {
            store.keep(store.window((2294, 1440))).unwrap();
            assert!(!store.0.join("remote-size").exists());
        }
    }
    #[test]
    fn a_way_of_packing_is_kept_and_gets_another_chance() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store(dir.path().join("state"));
        assert_eq!(store.packing(), Packing::Card);
        for packing in [Packing::Sharp, Packing::Processor, Packing::Card] {
            store.pack(packing).unwrap();
            assert_eq!(store.packing(), packing);
        }
        for name in ["video-420", "video-444"] {
            fs::write(store.0.join(name), "broken").unwrap();
        }
        store.pack(Packing::Processor).unwrap();
        assert!(store.refused(Packing::Card) && store.refused(Packing::Sharp));
        store.pack(Packing::Sharp).unwrap();
        assert!(!store.refused(Packing::Card) && !store.refused(Packing::Sharp));
        // What is known to work stays known.
        fs::write(store.0.join("video-420"), "works").unwrap();
        store.pack(Packing::Card).unwrap();
        assert!(store.has("video-420", "works"));
        fs::write(store.0.join("remote-video"), "nonsense").unwrap();
        assert_eq!(store.packing(), Packing::Card);
    }
    #[test]
    fn strange_sizes_are_ignored() {
        for words in [
            "",
            "x",
            "1920",
            "1920x",
            "-5x900",
            "639x900",
            "3841x900",
            "1280x2401",
            "a x b",
        ] {
            assert_eq!(Size::read(words), None, "{words}");
        }
        assert!(Size::read(" 640x480\n").is_some());
        for (w, h) in SIZES {
            assert!(Size::read(&format!("{w}x{h}")).is_some());
        }
    }
}
