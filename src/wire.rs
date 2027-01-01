//! A connection to the compositor beside the one of the shell, and waiting for its events.
use anyhow::{Context, Result};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    env,
    io::{self, ErrorKind},
    os::{fd::AsFd, unix::net::UnixStream},
    path::PathBuf,
};
use tokio::io::Interest;
use wayland_client::{Connection, EventQueue, backend::WaylandError};

/// An independent connection must not take ownership of the shell's inherited
/// WAYLAND_SOCKET file descriptor.
pub fn connect() -> Result<Connection> {
    let mut path =
        PathBuf::from(env::var_os("WAYLAND_DISPLAY").context("Missing WAYLAND_DISPLAY")?);
    if !path.is_absolute() {
        let runtime = env::var_os("XDG_RUNTIME_DIR").context("Missing XDG_RUNTIME_DIR")?;
        path = PathBuf::from(runtime).join(path);
    }
    Ok(Connection::from_socket(UnixStream::connect(path)?)?)
}

pub struct Wire(tokio::net::UnixStream);
impl Wire {
    /// The duplicate only signals readiness. The Wayland guard owns every read,
    /// including ancillary file descriptors, on the original socket.
    pub fn new(connection: &Connection) -> Result<Self> {
        let socket = UnixStream::from(connection.as_fd().try_clone_to_owned()?);
        socket.set_nonblocking(true)?;
        Ok(Self(tokio::net::UnixStream::from_std(socket)?))
    }
    /// Sends what is waiting, then reads once. May be dropped halfway.
    pub async fn read<S>(&self, queue: &mut EventQueue<S>) -> Result<()> {
        let blocked = |e: &WaylandError| matches!(e, WaylandError::Io(e) if e.kind() == ErrorKind::WouldBlock);
        if let Err(error) = queue.flush()
            && !blocked(&error)
        {
            return Err(error.into());
        }
        let Some(guard) = queue.prepare_read() else {
            return Ok(());
        };
        self.0.readable().await?;
        let read = self.0.try_io(Interest::READABLE, || {
            guard.read().map_err(|e| match e {
                WaylandError::Io(error) => error,
                error => io::Error::other(error),
            })?;
            // libwayland keeps quiet about an empty socket, but without that word tokio
            // takes it for readable for ever and this never sleeps again.
            let mut left = [PollFd::new(&self.0, PollFlags::IN)];
            match poll(&mut left, Some(&Timespec::default())) {
                Ok(0) => Err(ErrorKind::WouldBlock.into()),
                _ => Ok(()),
            }
        });
        match read {
            Err(error) if error.kind() != ErrorKind::WouldBlock => Err(error.into()),
            _ => Ok(()),
        }
    }
}
