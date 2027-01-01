//! Remote brightness. Separate, click-through Wayland surfaces, one over each monitor,
//! use alpha even when the main software renderer can only present opaque RGB pixels.
use crate::wire::{self, Wire};
use anyhow::Result;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::fd::AsFd,
    thread,
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{Instant, sleep, sleep_until},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_region::WlRegion,
        wl_registry,
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self as layer, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

// Round down at the limit. 179/255 would exceed 70% opacity.
const MAX_ALPHA: u8 = 178;
fn opacity(alpha: f32) -> u8 {
    if !alpha.is_finite() || alpha <= 0.0 {
        return 0;
    }
    ((alpha * 255.).round() as u8).min(MAX_ALPHA)
}

#[derive(Default)]
pub struct Dimmer {
    sender: Option<watch::Sender<u8>>,
}

impl Dimmer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Coalesce slider motion. No Wayland calls, file I/O or waits on the UI
    /// thread. Dropping the sender also tears down the overlay.
    pub fn set(&mut self, alpha: f32) {
        let value = opacity(alpha);
        if let Some(tx) = &self.sender
            && !tx.is_closed()
        {
            tx.send_if_modified(|current| {
                let changed = *current != value;
                *current = value;
                changed
            });
            return;
        }
        if value == 0 {
            return;
        }
        let (tx, rx) = watch::channel(value);
        let started = thread::Builder::new()
            .name("remote-dimmer".into())
            .spawn(move || {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    runtime.block_on(worker(rx));
                }
            });
        if started.is_ok() {
            self.sender = Some(tx);
        }
    }
}

async fn worker(mut rx: watch::Receiver<u8>) {
    let mut failures = 0;
    loop {
        let value = *rx.borrow_and_update();
        if value > 0 {
            let result = match wire::connect() {
                Ok(connection) => overlay(connection, &mut rx).await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                // A missing protocol must leave the screen undimmed, but a monitor that
                // vanished at the wrong moment should not end dimming for good.
                eprintln!("Remote dimming unavailable ({error})");
                failures += 1;
                if failures < 4 {
                    sleep(Duration::from_secs(2)).await;
                    continue;
                }
            }
            failures = 0;
        }
        if rx.changed().await.is_err() {
            break;
        }
    }
}

// A single immutable SHM pool contains all 1x1 premultiplied black pixels.
// Only the buffer offset changes, even while the previous pixel is in use.
fn pixels() -> Vec<u8> {
    (0..=MAX_ALPHA).flat_map(|a| [0, 0, 0, a]).collect()
}

/// How long to leave a monitor alone after the compositor closed its sheet.
const RETRY: Duration = Duration::from_millis(500);

/// The dark sheet over one monitor.
struct Shade {
    surface: WlSurface,
    viewport: WpViewport,
    role: ZwlrLayerSurfaceV1,
}
impl Drop for Shade {
    fn drop(&mut self) {
        self.role.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}

#[derive(Default)]
struct Sheet {
    size: Option<(i32, i32)>,
    dirty: bool,
    shown: u8,
    closed: bool,
    shade: Option<Shade>,
}
impl Sheet {
    fn configure(&mut self, width: u32, height: u32) {
        self.size = match (i32::try_from(width), i32::try_from(height)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        };
        self.dirty = true;
    }
}

/// Both are keyed by the registry name of the monitor.
#[derive(Default)]
struct State {
    monitors: BTreeSet<u32>,
    sheets: BTreeMap<u32, Sheet>,
}
impl State {
    /// Drop the sheets that lost their monitor or were closed. True if one was closed.
    fn tidy(&mut self) -> bool {
        let closed = self.sheets.values().any(|s| s.closed);
        self.sheets
            .retain(|name, s| !s.closed && self.monitors.contains(name));
        closed
    }
    fn bare(&self) -> Vec<u32> {
        self.monitors
            .iter()
            .filter(|name| !self.sheets.contains_key(name))
            .copied()
            .collect()
    }
}

/// Runs until the brightness is full again, following monitors as they come and go.
async fn overlay(connection: Connection, rx: &mut watch::Receiver<u8>) -> Result<()> {
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ())?;
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ())?;
    let bytes = pixels();
    let mut file = tempfile::tempfile()?;
    file.write_all(&bytes)?;
    let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, &qh, ());
    let cover = |name: u32| {
        let output: WlOutput = globals.registry().bind(name, 1, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        let role = shell.get_layer_surface(
            &surface,
            Some(&output),
            Layer::Overlay,
            "niri-desktop-dimmer".into(),
            &qh,
            name,
        );
        role.set_size(0, 0);
        role.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        role.set_exclusive_zone(-1);
        role.set_keyboard_interactivity(KeyboardInteractivity::None);
        let empty = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        surface.commit(); // The compositor must configure us before we attach a buffer.
        Shade {
            surface,
            viewport,
            role,
        }
    };

    let wire = Wire::new(&connection)?;
    let mut state = State {
        monitors: globals.contents().with_list(|all| {
            all.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| g.name)
                .collect()
        }),
        ..Default::default()
    };
    let mut wait = None;
    loop {
        queue.dispatch_pending(&mut state)?;
        let alpha = *rx.borrow_and_update();
        if alpha == 0 || rx.has_changed().is_err() {
            break;
        }
        if state.tidy() {
            wait = Some(Instant::now() + RETRY);
        }
        if wait.is_none_or(|until| until <= Instant::now()) {
            wait = None;
            for name in state.bare() {
                let shade = Some(cover(name));
                state.sheets.insert(
                    name,
                    Sheet {
                        shade,
                        ..Default::default()
                    },
                );
            }
        }
        for sheet in state.sheets.values_mut() {
            if let (Some((w, h)), Some(shade)) = (sheet.size, &sheet.shade)
                && (sheet.dirty || sheet.shown != alpha)
            {
                let buffer =
                    pool.create_buffer(i32::from(alpha) * 4, 1, 1, 4, Format::Argb8888, &qh, ());
                shade.viewport.set_destination(w, h);
                shade.surface.attach(Some(&buffer), 0, 0);
                shade.surface.damage(0, 0, w, h);
                shade.surface.commit();
                sheet.shown = alpha;
                sheet.dirty = false;
            }
        }
        tokio::select! {
            _ = rx.changed() => {}
            () = sleep_until(wait.unwrap_or_else(Instant::now)), if wait.is_some() => {}
            read = wire.read(&mut queue) => read?,
        }
    }
    drop(state);
    pool.destroy();
    connection.flush()?;
    Ok(())
}

impl Dispatch<ZwlrLayerSurfaceV1, u32> for State {
    fn event(
        state: &mut Self,
        role: &ZwlrLayerSurfaceV1,
        event: layer::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let layer::Event::Configure { serial, .. } = event {
            role.ack_configure(serial);
        }
        let Some(sheet) = state.sheets.get_mut(name) else {
            return;
        };
        match event {
            layer::Event::Configure { width, height, .. } => sheet.configure(width, height),
            layer::Event::Closed => sheet.closed = true,
            _ => (),
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            buffer.destroy();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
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
                state.monitors.insert(name);
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.monitors.remove(&name);
            }
            _ => (),
        }
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore ZwlrLayerShellV1);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpViewport);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_or_zero_opacity_never_connects_to_a_compositor() {
        let mut dimmer = Dimmer::new();
        for alpha in [0., -0.3, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            dimmer.set(alpha);
            assert!(dimmer.sender.is_none());
        }
    }

    #[test]
    fn black_pixels_remain_translucent_across_the_entire_range() {
        let data = pixels();
        let mut previous = 0;
        for step in 0..=1000 {
            let alpha = opacity(step as f32 / 1000.);
            assert!(alpha >= previous && f32::from(alpha) / 255. <= 0.70);
            let offset = usize::from(alpha) * 4;
            assert_eq!(&data[offset..offset + 4], &[0, 0, 0, alpha]);
            previous = alpha;
        }
        assert_eq!(opacity(0.5), 128);
        assert_eq!(opacity(0.70), MAX_ALPHA);
        assert_eq!(opacity(f32::MAX), MAX_ALPHA);
    }

    #[test]
    fn slider_coalesces_to_last_value_and_drop_stops_worker() {
        let (tx, mut rx) = watch::channel(0);
        let mut dimmer = Dimmer { sender: Some(tx) };
        for step in 0..=60 {
            dimmer.set(step as f32 / 100.);
        }
        assert_eq!(*rx.borrow_and_update(), opacity(0.60));
        dimmer.set(0.60);
        assert!(!rx.has_changed().unwrap());
        dimmer.set(0.);
        assert_eq!(*rx.borrow_and_update(), 0);
        drop(dimmer);
        assert!(rx.has_changed().is_err());
    }

    #[test]
    fn viewport_follows_configures_and_rejects_invalid_sizes() {
        let mut sheet = Sheet::default();
        assert_eq!(sheet.size, None);
        for (width, height) in [(1280, 800), (2294, 1441), (1920, 1080)] {
            sheet.dirty = false;
            sheet.configure(width, height);
            assert!(sheet.dirty);
            assert_eq!(sheet.size, Some((width as i32, height as i32)));
        }
        for bad in [0, u32::MAX] {
            sheet.configure(bad, 800);
            assert_eq!(sheet.size, None);
        }
    }

    #[test]
    fn every_monitor_gets_exactly_one_sheet() {
        let mut state = State {
            monitors: BTreeSet::from([4, 9]),
            ..Default::default()
        };
        assert_eq!(state.bare(), [4, 9]);
        for name in state.bare() {
            state.sheets.insert(name, Sheet::default());
        }
        assert!(!state.tidy() && state.bare().is_empty());

        // A monitor that is gone needs no retry; a closed sheet on a present one does.
        state.monitors.remove(&9);
        state.monitors.insert(12);
        assert!(!state.tidy());
        assert_eq!(state.bare(), [12]);
        state.sheets.get_mut(&4).unwrap().closed = true;
        assert!(state.tidy());
        assert_eq!(state.bare(), [4, 12]);
    }

    /// Dims for a while, so that an outside script can look at the surfaces.
    #[test]
    #[ignore = "requires a nested compositor and NIRI_DIMMER_TEST=seconds"]
    fn dims_a_nested_compositor() {
        let seconds = std::env::var("NIRI_DIMMER_TEST").unwrap().parse().unwrap();
        let mut dimmer = Dimmer::new();
        dimmer.set(0.5);
        thread::sleep(Duration::from_secs(seconds));
        dimmer.set(0.);
        thread::sleep(Duration::from_secs(1));
    }
}
