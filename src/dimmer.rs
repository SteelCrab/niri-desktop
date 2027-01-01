//! Remote brightness. This separate, click-through Wayland surface uses alpha
//! even when the main software renderer can only present opaque RGB pixels.
use anyhow::{Context, Result};
use std::{
    env,
    io::{ErrorKind, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    path::PathBuf,
    thread,
};
use tokio::{io::Interest, sync::watch};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    backend::WaylandError,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer,
        wl_compositor::WlCompositor,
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
                    .enable_io()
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
    loop {
        let value = *rx.borrow_and_update();
        if value > 0 {
            let result = match connect() {
                Ok(connection) => overlay(connection, &mut rx).await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                // A missing protocol must leave the screen undimmed.
                eprintln!("Remote dimming unavailable ({error})");
            }
        }
        if rx.changed().await.is_err() {
            break;
        }
    }
}

// An independent connection must not take ownership of the shell's inherited
// WAYLAND_SOCKET file descriptor.
fn connect() -> Result<Connection> {
    let mut path =
        PathBuf::from(env::var_os("WAYLAND_DISPLAY").context("Missing WAYLAND_DISPLAY")?);
    if !path.is_absolute() {
        let runtime = env::var_os("XDG_RUNTIME_DIR").context("Missing XDG_RUNTIME_DIR")?;
        path = PathBuf::from(runtime).join(path);
    }
    Ok(Connection::from_socket(UnixStream::connect(path)?)?)
}

// A single immutable SHM pool contains all 1x1 premultiplied black pixels.
// Only the buffer offset changes, even while the previous pixel is in use.
fn pixels() -> Vec<u8> {
    (0..=MAX_ALPHA).flat_map(|a| [0, 0, 0, a]).collect()
}

#[derive(Default)]
struct State {
    size: Option<(i32, i32)>,
    dirty: bool,
    closed: bool,
}

impl State {
    fn configure(&mut self, width: u32, height: u32) {
        self.size = match (i32::try_from(width), i32::try_from(height)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        };
        self.dirty = true;
    }
}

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
    let surface = compositor.create_surface(&qh, ());
    let viewport = viewporter.get_viewport(&surface, &qh, ());
    let role = shell.get_layer_surface(
        &surface,
        None,
        Layer::Overlay,
        "niri-desktop-dimmer".into(),
        &qh,
        (),
    );
    role.set_size(0, 0);
    role.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
    role.set_exclusive_zone(-1);
    role.set_keyboard_interactivity(KeyboardInteractivity::None);
    let empty = compositor.create_region(&qh, ());
    surface.set_input_region(Some(&empty));
    empty.destroy();
    surface.commit(); // The compositor must configure us before we attach a buffer.

    // The duplicate only signals readiness. The Wayland guard owns every read,
    // including ancillary file descriptors, on the original socket.
    let socket = UnixStream::from(connection.as_fd().try_clone_to_owned()?);
    socket.set_nonblocking(true)?;
    let socket = tokio::net::UnixStream::from_std(socket)?;
    let mut state = State::default();
    let mut shown = 0;
    loop {
        queue.dispatch_pending(&mut state)?;
        let alpha = *rx.borrow_and_update();
        if alpha == 0 || rx.has_changed().is_err() || state.closed {
            break;
        }
        if let Some((w, h)) = state.size
            && (state.dirty || shown != alpha)
        {
            let buffer =
                pool.create_buffer(i32::from(alpha) * 4, 1, 1, 4, Format::Argb8888, &qh, ());
            viewport.set_destination(w, h);
            surface.attach(Some(&buffer), 0, 0);
            surface.damage(0, 0, w, h);
            surface.commit();
            shown = alpha;
            state.dirty = false;
        }
        queue.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        tokio::select! {
            _ = rx.changed() => drop(guard),
            ready = socket.readable() => {
                ready?;
                let read = socket.try_io(Interest::READABLE, || guard.read().map_err(|e| match e {
                    WaylandError::Io(error) => error,
                    error => std::io::Error::other(error),
                }));
                if let Err(error) = read && error.kind() != ErrorKind::WouldBlock {
                    return Err(error.into());
                }
            }
        }
    }
    role.destroy();
    viewport.destroy();
    surface.destroy();
    pool.destroy();
    connection.flush()?;
    Ok(())
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        role: &ZwlrLayerSurfaceV1,
        event: layer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            layer::Event::Configure {
                serial,
                width,
                height,
            } => {
                role.ack_configure(serial);
                state.configure(width, height);
            }
            layer::Event::Closed => state.closed = true,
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
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlCompositor);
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
        let mut state = State::default();
        assert_eq!(state.size, None);
        for (width, height) in [(1280, 800), (2294, 1441), (1920, 1080)] {
            state.dirty = false;
            state.configure(width, height);
            assert!(state.dirty);
            assert_eq!(state.size, Some((width as i32, height as i32)));
        }
        for bad in [0, u32::MAX] {
            state.configure(bad, 800);
            assert_eq!(state.size, None);
        }
    }
}
