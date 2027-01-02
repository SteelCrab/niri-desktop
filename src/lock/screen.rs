//! The lock screen's side of the compositor: one covered surface for each monitor with the
//! wallpaper on it, and three small ones on top, which are all that is ever drawn again.
use super::{GONE, Key, Lock, PARTS, Part, REFUSED, UNLOCKED, Verdict, check};
use crate::{
    appearance, ipc, rest, settings, ui,
    wire::{self, Wire},
};
use anyhow::{Context, Result};
use iced::{
    Color, Event, Point, Size,
    advanced::{clipboard, graphics::Viewport, mouse::Cursor, renderer::Style},
    mouse, window,
};
use iced_runtime::{UserInterface, user_interface::Cache};
use rustix::{
    fs::{MemfdFlags, memfd_create},
    process::{Resource, Rlimit, Signal, setrlimit},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Write,
    os::fd::AsFd,
    thread,
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc::{UnboundedSender, unbounded_channel},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard},
        wl_output::WlOutput,
        wl_pointer::{self, ButtonState, WlPointer},
        wl_registry,
        wl_seat::{self, Capability, WlSeat},
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    wp::{
        cursor_shape::v1::client::{
            wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
        },
        fractional_scale::v1::client::{
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
            wp_fractional_scale_v1::{self, WpFractionalScaleV1},
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
};
use xkbcommon::xkb::{self, keysyms as sym};

/// niri-rdp ends a lock after a login from another computer, and it finds the lock screen by
/// the name of this program: it sends SIGUSR1 to every "swaylock" of the user. For the same
/// reason this process stays "dumpable"; otherwise its name would belong to root. A second
/// `niri-desktop lock` finds the first one in the same way.
const NAME: &std::ffi::CStr = c"swaylock";
/// How long the plain colour waits for the wallpaper to be read.
const PATIENCE: Duration = Duration::from_millis(250);
/// The screen goes dark after this long without a touch.
const DARK: Duration = Duration::from_secs(60);
/// What was typed and left alone is gone after this long.
const FORGET: Duration = Duration::from_secs(20);
const LEFT: u32 = 0x110; // linux/input-event-codes.h

enum News {
    /// The wallpaper for a monitor of this many pixels, in a file of its own size.
    Picture((u32, u32), Option<(File, u32, u32)>),
    Answer(Verdict, String),
    Open(bool),
    /// The computer does not sleep, for this reason.
    Stopped(rest::Power, rest::Obstacle),
}
/// How the compositor ended things.
#[derive(Clone, Copy, PartialEq)]
enum End {
    Unlock,
    Refused,
}

pub fn run() -> u8 {
    // A crash must not write the password to the disk.
    let none = Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    let _ = setrlimit(Resource::Core, none);
    let Ok(connection) = wire::connect() else {
        return GONE;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let ended = runtime
        .map_err(Into::into)
        .and_then(|runtime| runtime.block_on(watch(&connection)));
    match ended {
        Ok(End::Unlock) => UNLOCKED,
        Ok(End::Refused) => REFUSED,
        Err(error) => {
            eprintln!("The lock screen stopped ({error:#})");
            1
        }
    }
}

// ---- pictures ---------------------------------------------------------------------
/// The wallpaper in the byte order of the compositor, as dark as the words on it need.
fn picture(size: (u32, u32)) -> Option<(File, u32, u32)> {
    let (rgba, w, h) = appearance::still(size)?;
    let rgba = rgba.as_ref();
    let keep = (light(rgba, w as usize, h as usize) * 256.) as u32;
    let mut file = File::from(memfd_create("wallpaper", MemfdFlags::CLOEXEC).ok()?);
    let mut line = vec![0; w as usize * 4];
    for row in rgba.chunks_exact(w as usize * 4) {
        for (from, to) in row.chunks_exact(4).zip(line.chunks_exact_mut(4)) {
            let dim = |v: u8| ((u32::from(v) * keep) >> 8) as u8;
            to.copy_from_slice(&[dim(from[2]), dim(from[1]), dim(from[0]), 255]);
        }
        file.write_all(&line).ok()?;
    }
    Some((file, w, h))
}
/// How much light the picture keeps. White words have to stay readable on a bright sky, and a
/// dark photo is left almost as it is. It is the same everywhere: a change inside a bright
/// picture looks like a fault in it.
fn light(rgba: &[u8], w: usize, h: usize) -> f32 {
    let light = |v: u8| (f32::from(v) / 255.).powf(2.2);
    let bright = |left: f32, right: f32, top: f32, bottom: f32| {
        let span = |from: f32, to: f32, all: usize| {
            let (from, to) = ((from * all as f32) as usize, (to * all as f32) as usize);
            (from..to.min(all)).step_by((all / 160).max(1))
        };
        let mut seen: Vec<f32> = span(top, bottom, h)
            .flat_map(|y| span(left, right, w).map(move |x| (y * w + x) * 4))
            .filter_map(|at| rgba.get(at..at + 3))
            .map(|p| 0.2126 * light(p[0]) + 0.7152 * light(p[1]) + 0.0722 * light(p[2]))
            .collect();
        seen.sort_by(f32::total_cmp);
        seen.get(seen.len() * 9 / 10).copied().unwrap_or_default()
    };
    // The clock, and the signs in the corner.
    let most = bright(0.37, 0.63, 0.09, 0.3).max(bright(0.88, 1., 0., 0.07));
    // White on this has a contrast of 4.5.
    (0.18 / most.max(0.01)).powf(1. / 2.2).min(0.94)
}

// ---- surfaces ---------------------------------------------------------------------
struct Piece {
    surface: WlSurface,
    role: WlSubsurface,
    viewport: WpViewport,
    cache: Cache,
    /// Its size as drawn, before the zoom.
    size: Size,
    at: (i32, i32),
}
struct Monitor {
    surface: WlSurface,
    role: ExtSessionLockSurfaceV1,
    viewport: WpViewport,
    fraction: Option<WpFractionalScaleV1>,
    /// In 120ths, as the protocol counts.
    scale: u32,
    size: Option<(u32, u32)>,
    since: Instant,
    /// The picture it shows has this many pixels; `None` inside is the plain colour.
    shown: Option<Option<(u32, u32)>>,
    fresh: bool,
    pieces: Vec<Piece>,
}
impl Monitor {
    fn pixels(&self) -> Option<(u32, u32)> {
        let (w, h) = self.size?;
        let scaled = |v: u32| ((v * self.scale) as f32 / 120.).round().max(1.) as u32;
        Some((scaled(w), scaled(h)))
    }
    /// Everything grows with the monitor, so that it can be read from the same distance.
    fn zoom(&self, part: Part) -> f32 {
        let (w, h) = self.size.unwrap_or((1920, 1080));
        let (w, h) = (w as f32, h as f32);
        // The clock may shrink, but small words would be hard to read.
        let least = match part {
            Part::Clock => 0.62,
            _ => (w / 430.).min(h / 480.).clamp(0.62, 1.),
        };
        (h / 1000.).min(w / 900.).clamp(least, 1.8)
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        for piece in &self.pieces {
            piece.role.destroy();
            piece.viewport.destroy();
            piece.surface.destroy();
        }
        if let Some(fraction) = &self.fraction {
            fraction.destroy();
        }
        self.viewport.destroy();
        self.role.destroy();
        self.surface.destroy();
    }
}
struct Hand {
    pointer: WlPointer,
    shape: Option<WpCursorShapeDeviceV1>,
}
/// Something on this screen that is under the pointer: monitor and piece.
type Spot = (u32, usize);

struct State {
    lock: Lock,
    /// Keyed by the registry name of the monitor.
    monitors: BTreeMap<u32, Monitor>,
    outputs: BTreeSet<u32>,
    locked: bool,
    finished: bool,
    dirty: [bool; 3],
    renderer: iced::Renderer,
    pictures: BTreeMap<(u32, u32), Option<(File, u32, u32)>>,
    asked: BTreeSet<(u32, u32)>,
    news: UnboundedSender<News>,
    shapes: Option<WpCursorShapeManagerV1>,
    keyboard: Option<WlKeyboard>,
    hand: Option<Hand>,
    under: Option<(Spot, Point)>,
    events: Vec<Event>,
    context: xkb::Context,
    keys: Option<xkb::State>,
    /// Delay and interval of a held key, and the one that is held.
    rhythm: (Duration, Duration),
    held: Option<(u32, Instant)>,
    /// The last time somebody touched anything, and whether the screen may go dark after that.
    touched: Instant,
    darkens: bool,
    dark: bool,
}

async fn watch(connection: &Connection) -> Result<End> {
    let (globals, mut queue) = registry_queue_init::<State>(connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ())?;
    let sub: WlSubcompositor = globals.bind(&qh, 1..=1, ())?;
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ())?;
    let manager: ExtSessionLockManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .context("the compositor cannot be locked")?;
    let fractions: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    // From here on nobody can type into a window any more.
    let role = manager.lock(&qh, ());
    connection.flush()?;
    let _seat: WlSeat = globals.bind(&qh, 1..=5, ())?;

    let mut release = signal(SignalKind::user_defined1())?;
    let mut relock = signal(SignalKind::from_raw(Signal::URG.as_raw()))?;
    let _ = rustix::thread::set_name(NAME);
    let (news, mut heard) = unbounded_channel();
    let remote = settings::remote_session();
    let saved = ipc::read("settings.json");
    let mut s = State {
        lock: Lock::new(appearance::theme_now(), remote),
        monitors: BTreeMap::new(),
        outputs: globals.contents().with_list(|all| {
            all.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| g.name)
                .collect()
        }),
        locked: false,
        finished: false,
        dirty: [false; 3],
        renderer: iced::Renderer::new(ui::SANS, 15.into()),
        pictures: BTreeMap::new(),
        asked: BTreeSet::new(),
        news: news.clone(),
        shapes: globals.bind(&qh, 1..=1, ()).ok(),
        keyboard: None,
        hand: None,
        under: None,
        events: vec![],
        context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        keys: None,
        rhythm: (Duration::from_millis(600), Duration::from_millis(40)),
        held: None,
        touched: Instant::now(),
        // What somebody far away looks at is this very screen.
        darkens: !remote && saved["lock_dark"] != false,
        dark: false,
    };
    thread::spawn(move || news.send(News::Open(check::open())));
    let plain = plain(&shm, &qh, appearance::night())?;
    let wire = Wire::new(connection)?;
    let mut free = false;
    loop {
        queue.dispatch_pending(&mut s)?;
        if s.finished {
            if s.locked {
                role.unlock_and_destroy();
            } else {
                role.destroy();
            }
            connection.roundtrip()?;
            return Ok(if s.locked { End::Unlock } else { End::Refused });
        }
        // Before the compositor has confirmed the lock there is nothing to undo.
        if free && s.locked {
            role.unlock_and_destroy();
            connection.roundtrip()?;
            return Ok(End::Unlock);
        }
        let outputs = s.outputs.clone();
        s.monitors.retain(|name, _| outputs.contains(name));
        for name in outputs {
            s.monitors.entry(name).or_insert_with(|| {
                let output: WlOutput = globals.registry().bind(name, 1, &qh, ());
                let surface = compositor.create_surface(&qh, ());
                let piece = |_| {
                    let small = compositor.create_surface(&qh, ());
                    let role = sub.get_subsurface(&small, &surface, &qh, ());
                    role.set_desync();
                    Piece {
                        viewport: viewporter.get_viewport(&small, &qh, ()),
                        surface: small,
                        role,
                        cache: Cache::default(),
                        size: Size::ZERO,
                        at: (0, 0),
                    }
                };
                Monitor {
                    pieces: PARTS.iter().map(piece).collect(),
                    role: role.get_lock_surface(&surface, &output, &qh, name),
                    viewport: viewporter.get_viewport(&surface, &qh, ()),
                    fraction: fractions
                        .as_ref()
                        .map(|f| f.get_fractional_scale(&surface, &qh, name)),
                    surface,
                    scale: 120,
                    size: None,
                    since: Instant::now(),
                    shown: None,
                    fresh: false,
                }
            });
        }
        s.point();
        s.pass();
        if let Some(words) = s.lock.submitted.take() {
            let news = s.news.clone();
            tokio::spawn(async move {
                let (verdict, said) = check::ask(words).await;
                let _ = news.send(News::Answer(verdict, said));
            });
        }
        if let Some(power) = s.lock.wanted.take() {
            let news = s.news.clone();
            tokio::spawn(async move {
                let stopped = match rest::obstacle(power, false, false).await {
                    None => rest::go(power, false, false)
                        .await
                        .map(rest::Obstacle::Never),
                    found => found,
                };
                if let Some(why) = stopped {
                    let _ = news.send(News::Stopped(power, why));
                }
            });
        }
        s.cover(&shm, &plain, &qh)?;
        s.draw(&shm, &qh)?;
        tokio::select! {
            read = wire.read(&mut queue) => read?,
            Some(news) = heard.recv() => match news {
                News::Picture(size, picture) => {
                    s.pictures.insert(size, picture);
                }
                News::Open(open) => s.lock.open = open,
                News::Stopped(power, why) => {
                    s.lock.stopped(power, why);
                    s.touch(Part::Field);
                }
                News::Answer(verdict, said) => {
                    // A new request to lock goes first if it is there, as a key or as a signal.
                    // The runtime notices signals only when it gets a turn.
                    queue.roundtrip(&mut s)?;
                    tokio::task::yield_now().await;
                    tokio::select! {
                        biased;
                        _ = relock.recv() => s.relock(),
                        () = std::future::ready(()) => {}
                    }
                    free |= s.lock.answer(verdict, said);
                    s.touch(Part::Field);
                }
            },
            _ = release.recv() => free = true,
            _ = relock.recv() => {
                // What was typed before it may still be on its way.
                queue.roundtrip(&mut s)?;
                s.relock();
            }
            () = tokio::time::sleep(s.soon()) => {}
        }
        // The password check needs its turn even if the compositor never stops talking.
        tokio::task::yield_now().await;
    }
}
fn plain(shm: &WlShm, qh: &QueueHandle<State>, color: Color) -> Result<WlBuffer> {
    let [r, g, b, _] = color.into_rgba8();
    let mut file = File::from(memfd_create("plain", MemfdFlags::CLOEXEC)?);
    file.write_all(&[b, g, r, 255])?;
    let pool = shm.create_pool(file.as_fd(), 4, qh, ());
    let buffer = pool.create_buffer(0, 1, 1, 4, Format::Xrgb8888, qh, false);
    pool.destroy();
    Ok(buffer)
}
/// What was drawn, in the byte order of the compositor. iced's own `screenshot` leaves the edge
/// empty when the scale is below 1.
fn print(renderer: &mut iced::Renderer, (w, h): (u32, u32), scale: f32) -> Result<Vec<u8>> {
    let mut image = vec![0; w as usize * h as usize * 4];
    let size = Size::new(w, h);
    let whole = iced::Rectangle::with_size(Size::new(w as f32 / scale, h as f32 / scale));
    renderer.draw(
        &mut tiny_skia::PixmapMut::from_bytes(&mut image, w, h).context("an empty picture")?,
        &mut tiny_skia::Mask::new(w, h).context("an empty picture")?,
        &Viewport::with_physical_size(size, scale),
        &[whole],
        Color::TRANSPARENT,
    );
    Ok(image)
}
impl State {
    fn touch(&mut self, part: Part) {
        self.dirty[part as usize] = true;
    }
    /// Somebody asks for the lock again.
    fn relock(&mut self) {
        self.lock.relock();
        self.dirty = [true; 3];
    }
    /// Somebody is there.
    fn wake(&mut self) {
        self.touched = Instant::now();
        // niri switches the monitors on by itself.
        self.dark = false;
    }
    /// What changes with time alone.
    fn pass(&mut self) {
        for part in self.lock.pass() {
            self.touch(part);
        }
        if let Some((key, next)) = self.held
            && next <= Instant::now()
        {
            self.held = Some((key, Instant::now() + self.rhythm.1));
            self.press(key, true);
        }
        if !self.lock.typed.0.is_empty() && self.touched.elapsed() >= FORGET {
            self.lock.typed.wipe();
            self.lock.reveal = false;
            self.touch(Part::Field);
        }
        if self.darkens
            && self.locked
            && !self.dark
            && self.touched.elapsed() >= DARK
            && !rest::kept_awake()
        {
            self.dark = true;
            ipc::spawn("niri", &["msg", "action", "power-off-monitors"]);
        }
        // The field follows its shaking without being drawn again.
        let shake = self.lock.shake().unwrap_or_default();
        for monitor in self.monitors.values_mut() {
            monitor.place(shake);
        }
    }
    fn soon(&self) -> Duration {
        let mut soon = self.lock.soon();
        if self.lock.shake().is_some() {
            soon = Duration::from_millis(16);
        }
        if let Some((_, next)) = self.held {
            soon = soon.min(next.saturating_duration_since(Instant::now()));
        }
        for monitor in self.monitors.values().filter(|m| m.size.is_some()) {
            if monitor.shown.is_none() {
                soon = soon.min(PATIENCE.saturating_sub(monitor.since.elapsed()));
            }
        }
        soon.max(Duration::from_millis(1))
    }
    fn press(&mut self, code: u32, again: bool) {
        let Some(keys) = &self.keys else { return };
        let code = xkb::Keycode::new(code + 8);
        let on = |name| keys.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
        let with = on(xkb::MOD_NAME_CTRL) || on(xkb::MOD_NAME_ALT) || on(xkb::MOD_NAME_LOGO);
        let key = match keys.key_get_one_sym(code).raw() {
            sym::KEY_Return | sym::KEY_KP_Enter if again => return,
            sym::KEY_Return | sym::KEY_KP_Enter => Key::Enter,
            sym::KEY_BackSpace if with => Key::Clear,
            sym::KEY_BackSpace => Key::Back,
            sym::KEY_Escape => Key::Clear,
            sym::KEY_u | sym::KEY_a if with => Key::Clear,
            sym::KEY_l | sym::KEY_L if with => Key::Lock,
            _ if with => return,
            _ => Key::Other,
        };
        let words = keys.key_get_utf8(code);
        if self.lock.key(key, &words) {
            self.touch(Part::Field);
            if matches!(key, Key::Clear | Key::Lock) {
                self.touch(Part::Corner);
            }
        }
    }
    /// Shows the wallpaper, or a plain colour while there is none. Nothing else is ever below.
    fn cover(&mut self, shm: &WlShm, plain: &WlBuffer, qh: &QueueHandle<State>) -> Result<()> {
        for monitor in self.monitors.values_mut() {
            let (Some(pixels), Some((w, h))) = (monitor.pixels(), monitor.size) else {
                continue;
            };
            if self.asked.insert(pixels) {
                let news = self.news.clone();
                thread::spawn(move || news.send(News::Picture(pixels, picture(pixels))));
            }
            let found = self.pictures.get(&pixels);
            let wanted = match found {
                Some(Some(_)) => Some(pixels),
                Some(None) => None,
                // Not read yet. A size the compositor asked for needs an answer, though.
                None if monitor.shown.is_none() && monitor.since.elapsed() < PATIENCE => continue,
                None => None,
            };
            if monitor.shown == Some(wanted) && !monitor.fresh {
                continue;
            }
            let buffer = match (found, wanted) {
                (Some(Some((file, w, h))), Some(_)) => {
                    let (w, h) = (i32::try_from(*w)?, i32::try_from(*h)?);
                    let pool = shm.create_pool(file.as_fd(), w * h * 4, qh, ());
                    let buffer = pool.create_buffer(0, w, h, w * 4, Format::Xrgb8888, qh, true);
                    pool.destroy();
                    buffer
                }
                _ => plain.clone(),
            };
            let first = monitor.shown.is_none() || monitor.fresh;
            monitor.surface.attach(Some(&buffer), 0, 0);
            monitor.viewport.set_destination(w as i32, h as i32);
            monitor.surface.damage(0, 0, i32::MAX, i32::MAX);
            monitor.surface.commit();
            monitor.shown = Some(wanted);
            monitor.fresh = false;
            if first {
                self.dirty = [true; 3];
            }
        }
        Ok(())
    }
    /// Lets the widget under the pointer see what the pointer did.
    fn point(&mut self) {
        if self.events.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.events);
        let Some(((name, index), at)) = self.under else {
            self.dirty = [true; 3];
            return;
        };
        let Some(piece) = self
            .monitors
            .get_mut(&name)
            .and_then(|m| m.pieces.get_mut(index))
        else {
            return;
        };
        let mut said = vec![];
        let view = self.lock.view(PARTS[index]);
        let cache = std::mem::take(&mut piece.cache);
        let mut face = UserInterface::build(view, piece.size, cache, &mut self.renderer);
        let _ = face.update(
            &events,
            Cursor::Available(at),
            &mut self.renderer,
            &mut clipboard::Null,
            &mut said,
        );
        piece.cache = face.into_cache();
        self.touch(PARTS[index]);
        for msg in said {
            self.lock.update(msg);
            self.dirty = [true; 3];
        }
    }
    fn draw(&mut self, shm: &WlShm, qh: &QueueHandle<State>) -> Result<()> {
        let shake = self.lock.shake().unwrap_or_default();
        for (&name, monitor) in &mut self.monitors {
            if monitor.shown.is_none() {
                continue;
            }
            let zooms = PARTS.map(|part| monitor.zoom(part));
            for (index, piece) in monitor.pieces.iter_mut().enumerate() {
                if !self.dirty[index] {
                    continue;
                }
                let zoom = zooms[index];
                let scale = monitor.scale as f32 / 120. * zoom;
                piece.size = ui::natural(self.lock.view(PARTS[index]), 900.);
                let cursor = match self.under {
                    Some((spot, at)) if spot == (name, index) => Cursor::Available(at),
                    _ => Cursor::Unavailable,
                };
                let view = self.lock.view(PARTS[index]);
                let cache = std::mem::take(&mut piece.cache);
                let mut face = UserInterface::build(view, piece.size, cache, &mut self.renderer);
                let now = Event::Window(window::Event::RedrawRequested(Instant::now()));
                let _ = face.update(
                    &[now],
                    cursor,
                    &mut self.renderer,
                    &mut clipboard::Null,
                    &mut vec![],
                );
                let style = Style {
                    text_color: Color::WHITE,
                };
                face.draw(&mut self.renderer, &self.lock.theme, &style, cursor);
                piece.cache = face.into_cache();
                let pixels = |v: f32| (v * scale).ceil().max(1.) as u32;
                let (w, h) = (pixels(piece.size.width), pixels(piece.size.height));
                let image = print(&mut self.renderer, (w, h), scale)?;
                let mut file = File::from(memfd_create("piece", MemfdFlags::CLOEXEC)?);
                file.write_all(&image)?;
                let (w, h) = (i32::try_from(w)?, i32::try_from(h)?);
                let pool = shm.create_pool(file.as_fd(), w * h * 4, qh, ());
                let buffer = pool.create_buffer(0, w, h, w * 4, Format::Argb8888, qh, true);
                pool.destroy();
                let wide = |v: f32| (v * zoom).round().max(1.) as i32;
                piece
                    .viewport
                    .set_destination(wide(piece.size.width), wide(piece.size.height));
                piece.surface.attach(Some(&buffer), 0, 0);
                piece.surface.damage(0, 0, i32::MAX, i32::MAX);
                piece.surface.commit();
            }
            monitor.place(shake);
        }
        self.dirty = [false; 3];
        Ok(())
    }
}
impl Monitor {
    /// The clock hangs where the one of the bar grew from, the field stands on the dock's
    /// place, and the signs keep their corner.
    fn place(&mut self, shake: f32) {
        let Some((w, h)) = self.size.filter(|_| self.shown.is_some()) else {
            return;
        };
        let (w, h) = (w as f32, h as f32);
        let zooms = PARTS.map(|part| self.zoom(part));
        let mut moved = false;
        for ((part, zoom), piece) in PARTS.into_iter().zip(zooms).zip(&mut self.pieces) {
            let (wide, tall) = (piece.size.width * zoom, piece.size.height * zoom);
            let (x, y) = match part {
                Part::Clock => ((w - wide) / 2., h * 0.11),
                Part::Field => ((w - wide) / 2. + shake * zoom, h - tall - 28. * zoom),
                Part::Corner => (w - wide - 16. * zoom, 10. * zoom),
            };
            let at = (x.round() as i32, y.round() as i32);
            if piece.at != at {
                piece.at = at;
                piece.role.set_position(at.0, at.1);
                // niri moves it with its own commit, other compositors with the one below.
                piece.surface.commit();
                moved = true;
            }
        }
        // A new size goes out with its picture, in `cover`.
        if moved && !self.fresh {
            self.surface.commit();
        }
    }
}

// ---- what the compositor says --------------------------------------------------------
impl Dispatch<ExtSessionLockV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => {
                s.locked = true;
                super::report_locked();
            }
            ext_session_lock_v1::Event::Finished => s.finished = true,
            _ => {}
        }
    }
}
impl Dispatch<ExtSessionLockSurfaceV1, u32> for State {
    fn event(
        s: &mut Self,
        role: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        else {
            return;
        };
        role.ack_configure(serial);
        if let Some(monitor) = s.monitors.get_mut(name)
            && width > 0
            && height > 0
        {
            if monitor.size.is_none() {
                monitor.since = Instant::now();
            }
            monitor.size = Some((width, height));
            monitor.fresh = true;
        }
    }
}
impl Dispatch<WpFractionalScaleV1, u32> for State {
    fn event(
        s: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(monitor) = s.monitors.get_mut(name)
            && scale > 0
        {
            monitor.scale = scale;
            s.dirty = [true; 3];
        }
    }
}
/// True for a buffer that is used once.
impl Dispatch<WlBuffer, bool> for State {
    fn event(
        _: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        once: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) && *once {
            buffer.destroy();
        }
    }
}
impl Dispatch<WlSeat, ()> for State {
    fn event(
        s: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(able),
        } = event
        else {
            return;
        };
        if !able.contains(Capability::Keyboard) {
            s.keyboard = None;
            s.held = None;
        } else if s.keyboard.is_none() {
            s.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if !able.contains(Capability::Pointer) {
            s.hand = None;
            s.under = None;
        } else if s.hand.is_none() {
            let pointer = seat.get_pointer(qh, ());
            let shape = s
                .shapes
                .as_ref()
                .map(|all| all.get_pointer(&pointer, qh, ()));
            s.hand = Some(Hand { pointer, shape });
        }
    }
}
impl Drop for Hand {
    fn drop(&mut self) {
        if let Some(shape) = &self.shape {
            shape.destroy();
        }
        if self.pointer.version() >= 3 {
            self.pointer.release();
        }
    }
}
impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        s: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                // SAFETY: the compositor keeps the file as it is; it is mapped and copied here.
                let map = unsafe {
                    xkb::Keymap::new_from_fd(
                        &s.context,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                };
                if let Ok(Some(map)) = map {
                    s.keys = Some(xkb::State::new(&map));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let Some(keys) = &mut s.keys else { return };
                keys.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                let caps = keys.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_LOCKED);
                if caps != s.lock.caps {
                    s.lock.caps = caps;
                    s.touch(Part::Field);
                }
            }
            wl_keyboard::Event::Key { key, state, .. } => {
                s.wake();
                if state == WEnum::Value(KeyState::Pressed) {
                    let repeats = s.keys.as_ref().is_some_and(|keys| {
                        keys.get_keymap().key_repeats(xkb::Keycode::new(key + 8))
                    });
                    s.held = (repeats && s.rhythm.1 > Duration::ZERO)
                        .then(|| (key, Instant::now() + s.rhythm.0));
                    s.press(key, false);
                } else if s.held.is_some_and(|(held, _)| held == key) {
                    s.held = None;
                }
            }
            wl_keyboard::Event::Leave { .. } => s.held = None,
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                let rate = u64::try_from(rate).unwrap_or_default();
                s.rhythm = (
                    Duration::from_millis(u64::try_from(delay).unwrap_or(600)),
                    Duration::from_millis(1000u64.checked_div(rate).unwrap_or_default()),
                );
            }
            _ => {}
        }
    }
}
impl Dispatch<WlPointer, ()> for State {
    fn event(
        s: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let point = |s: &State, spot: Spot, x: f64, y: f64| {
            let zoom = s
                .monitors
                .get(&spot.0)
                .map_or(1., |m| m.zoom(PARTS[spot.1]));
            Point::new(x as f32 / zoom, y as f32 / zoom)
        };
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                if let Some(shape) = s.hand.as_ref().and_then(|h| h.shape.as_ref()) {
                    shape.set_shape(serial, Shape::Default);
                }
                let spot = s.monitors.iter().find_map(|(name, monitor)| {
                    let index = monitor.pieces.iter().position(|p| p.surface == surface)?;
                    Some((*name, index))
                });
                s.under = spot.map(|spot| (spot, point(s, spot, surface_x, surface_y)));
                s.dirty = [true; 3];
            }
            wl_pointer::Event::Leave { .. } => {
                s.under = None;
                s.dirty = [true; 3];
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                s.wake();
                if let Some((spot, _)) = s.under {
                    let position = point(s, spot, surface_x, surface_y);
                    s.under = Some((spot, position));
                    s.events
                        .push(Event::Mouse(mouse::Event::CursorMoved { position }));
                }
            }
            wl_pointer::Event::Button {
                button: LEFT,
                state,
                ..
            } => {
                s.wake();
                let down = state == WEnum::Value(ButtonState::Pressed);
                if s.under.is_some() {
                    let button = mouse::Button::Left;
                    s.events.push(Event::Mouse(if down {
                        mouse::Event::ButtonPressed(button)
                    } else {
                        mouse::Event::ButtonReleased(button)
                    }));
                } else if down && std::mem::take(&mut s.lock.menu) {
                    s.touch(Part::Corner);
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        s: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name, interface, ..
            } if interface == "wl_output" => {
                s.outputs.insert(name);
            }
            wl_registry::Event::GlobalRemove { name } => {
                s.outputs.remove(&name);
            }
            _ => {}
        }
    }
}
delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlSubcompositor);
delegate_noop!(State: ignore WlSubsurface);
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpViewport);
delegate_noop!(State: ignore WpCursorShapeManagerV1);
delegate_noop!(State: ignore WpCursorShapeDeviceV1);
delegate_noop!(State: ignore WpFractionalScaleManagerV1);
delegate_noop!(State: ignore ExtSessionLockManagerV1);

#[cfg(test)]
mod tests {
    #[test]
    fn white_words_stay_readable_on_any_picture() {
        let light = |v: f32| (v / 255.).powf(2.2);
        for (sky, ground) in [(255u8, 255u8), (255, 0), (0, 255), (0, 0), (120, 90)] {
            let (w, h) = (64, 100);
            let rgba: Vec<u8> = (0..h)
                .flat_map(|y| {
                    let v = if y < 50 { sky } else { ground };
                    [v, v, v, 255].repeat(w)
                })
                .collect();
            let keep = super::light(&rgba, w, h);
            for y in 9..30 {
                let back = light(f32::from(rgba[y * w * 4]) * keep);
                assert!(1.05 / (back + 0.05) >= 4.4, "{sky} {y}: {back}");
            }
            assert!((0.3..=0.94).contains(&keep));
            // A dark sky needs nothing, whatever is below.
            assert!(sky > 0 || keep > 0.93);
        }
    }
}
