//! Takes the clicks on the wallpaper. niri passes none to the wallpaper itself, which lies in
//! the backdrop behind its workspaces. One clear pixel, stretched over each monitor, does it;
//! a surface of the shell would keep a picture as large as the monitor for nothing.
use crate::{Message, wire};
use anyhow::Result;
use iced::futures::{Stream, channel::mpsc::Sender};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::fd::AsFd,
    thread,
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_pointer::{self, ButtonState, WlPointer},
        wl_registry,
        wl_seat::{self, Capability, WlSeat},
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self as layer, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

// linux/input-event-codes.h
const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

pub fn clicks() -> impl Stream<Item = Message> {
    iced::stream::channel(8, async move |out| {
        let _ = thread::Builder::new()
            .name("ground".into())
            .spawn(move || follow(&out));
    })
}
/// A monitor that vanishes at the wrong moment can end the connection, so try again.
fn follow(out: &Sender<Message>) {
    for _ in 0..20 {
        if let Err(error) = wire::connect().and_then(|c| watch(&c, out.clone())) {
            eprintln!("No clicks on the wallpaper for now ({error})");
        }
        if out.is_closed() {
            return;
        }
        thread::sleep(Duration::from_secs(3));
    }
}

struct Sheet {
    surface: WlSurface,
    viewport: WpViewport,
    role: ZwlrLayerSurfaceV1,
}
impl Drop for Sheet {
    fn drop(&mut self) {
        self.role.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}
/// Monitors and sheets are keyed by the registry name of the monitor.
struct State {
    out: Sender<Message>,
    monitors: BTreeSet<u32>,
    sheets: BTreeMap<u32, Sheet>,
    closed: bool,
    clear: WlBuffer,
    shapes: Option<WpCursorShapeManagerV1>,
    pointer: Option<(WlPointer, Option<WpCursorShapeDeviceV1>)>,
}

fn watch(connection: &Connection, out: Sender<Message>) -> Result<()> {
    let (globals, mut queue) = registry_queue_init::<State>(connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 1..=4, ())?;
    let shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ())?;
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ())?;
    let _seat: WlSeat = globals.bind(&qh, 1..=5, ())?;
    let mut file = tempfile::tempfile()?;
    file.write_all(&[0; 4])?;
    let pool = shm.create_pool(file.as_fd(), 4, &qh, ());
    let mut state = State {
        out,
        monitors: globals.contents().with_list(|all| {
            all.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| g.name)
                .collect()
        }),
        sheets: BTreeMap::new(),
        closed: false,
        clear: pool.create_buffer(0, 1, 1, 4, Format::Argb8888, &qh, ()),
        shapes: globals.bind(&qh, 1..=1, ()).ok(),
        pointer: None,
    };
    loop {
        if std::mem::take(&mut state.closed) {
            // Closed with its monitor, or before the news that the monitor is gone.
            thread::sleep(Duration::from_millis(500));
            queue.roundtrip(&mut state)?;
        }
        let monitors = state.monitors.clone();
        state.sheets.retain(|name, _| monitors.contains(name));
        for name in monitors {
            state.sheets.entry(name).or_insert_with(|| {
                let output: WlOutput = globals.registry().bind(name, 1, &qh, ());
                let surface = compositor.create_surface(&qh, ());
                let role = shell.get_layer_surface(
                    &surface,
                    Some(&output),
                    Layer::Background,
                    "niri-desktop-ground".into(),
                    &qh,
                    name,
                );
                role.set_size(0, 0);
                role.set_anchor(Anchor::all());
                role.set_exclusive_zone(-1);
                role.set_keyboard_interactivity(KeyboardInteractivity::None);
                surface.commit(); // The compositor answers with the size.
                Sheet {
                    viewport: viewporter.get_viewport(&surface, &qh, ()),
                    surface,
                    role,
                }
            });
        }
        if state.out.is_closed() {
            return Ok(());
        }
        queue.blocking_dispatch(&mut state)?;
    }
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
        match event {
            layer::Event::Configure {
                serial,
                width,
                height,
            } => {
                role.ack_configure(serial);
                let Some(sheet) = state.sheets.get(name) else {
                    return;
                };
                if let (Ok(w @ 1..), Ok(h @ 1..)) = (i32::try_from(width), i32::try_from(height)) {
                    sheet.viewport.set_destination(w, h);
                    sheet.surface.attach(Some(&state.clear), 0, 0);
                    sheet.surface.damage(0, 0, w, h);
                    sheet.surface.commit();
                }
            }
            layer::Event::Closed => {
                state.sheets.remove(name);
                state.closed = true;
            }
            _ => (),
        }
    }
}
impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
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
        if !able.contains(Capability::Pointer) {
            state.pointer = None;
        } else if state.pointer.is_none() {
            let pointer = seat.get_pointer(qh, ());
            let shape = state
                .shapes
                .as_ref()
                .map(|s| s.get_pointer(&pointer, qh, ()));
            state.pointer = Some((pointer, shape));
        }
    }
}
impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // Otherwise it keeps the look it had over the last window.
            wl_pointer::Event::Enter { serial, .. } => {
                if let Some((_, Some(shape))) = &state.pointer {
                    shape.set_shape(serial, Shape::Default);
                }
            }
            wl_pointer::Event::Button {
                button: button @ (LEFT | RIGHT),
                state: WEnum::Value(ButtonState::Pressed),
                ..
            } => {
                let _ = state.out.try_send(Message::Ground(button == RIGHT));
            }
            _ => (),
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
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpViewport);
delegate_noop!(State: ignore WpCursorShapeManagerV1);
delegate_noop!(State: ignore WpCursorShapeDeviceV1);
delegate_noop!(State: ignore ZwlrLayerShellV1);
