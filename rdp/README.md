# niri-rdp

This optional server starts one user's niri session on a Linux virtual terminal.
It uses FreeRDP 3 for RDP, PAM for the user's Linux login, and Wayland for
screen capture and input. It can resize the desktop, forward text and audio,
and send the cursor separately. Disconnecting requests a swaylock lock and
keeps the session running.

## Before you start

- Install the desktop configuration from the parent project first. The service
  reads [native.kdl](../config/niri/native.kdl) from `~/.config/niri/native.kdl`.
- This setup uses a physical seat and display. Review the output names and
  monitor settings in that file. Panel dimming assumes `intel_backlight`.
  Check the local screen before relying on dimming for privacy. When the
  remote session ends on its active VT, the screen helper returns to tty1.
- The templates target a Debian-style PAM stack, systemd/logind, polkit,
  `niri`, `swaylock`, `chvt`, `waitpid`, and PulseAudio or PipeWire with
  `pactl`. For GNOME keyring integration install its PAM module. The prompts
  and service locale use Korean.
- The server uses TLS with PAM and has no Network Level Authentication.
  Restrict access to trusted networks. Inspect the unit's address filters
  and verify host firewall rules before starting it. No router settings,
  existing RDP servers or login-ban rules are changed by the installer.

## Build and test

From this directory on Ubuntu, install the development dependencies and
run the offline checks as your regular user.

```sh
sudo apt install build-essential pkg-config freerdp3-dev libwinpr3-dev \
    libpam0g-dev libwayland-dev libwayland-bin libpango1.0-dev libsystemd-dev libpulse-dev \
    libffmpeg-nvenc-dev
./build.sh
python3 test/install.py
```

`libffmpeg-nvenc-dev` holds headers only. The NVIDIA driver's own libraries are
opened when a client connects, so the same program runs on computers without them.

The build regenerates Wayland bindings in `build/` using `wayland-scanner`.
The XML files in [proto](proto/) retain their upstream copyright and license
notices. The test renders units in a temporary directory and checks input
validation, overwrite protection, and removal of unchanged files. It opens
no ports.

## Install and connect

Choose an unused TCP port and a free VT. In this example the account is
the current user, the port is 3390 and the VT is 8. To inspect the files
first, run `./install.sh --stage preview "$USER" 3390 8` with a new directory.

```sh
sudo ./install.sh "$USER" 3390 8
sudo systemctl start niri-rdp.service
```

Installation writes files under `/usr/local/libexec` and `/etc`. It refuses
to overwrite existing files and leaves activation to the separate start
command. For automatic startup, use `sudo systemctl enable niri-rdp.service`
after confirming that the session works.

Connect to the host and chosen port with the configured Linux account and
password. The client must send those credentials when connecting. In Windows
App on macOS, select the saved credential for this account. Save any work
before approving the prompt to close an existing GNOME desktop.

View logs with `journalctl -u niri-rdp -u niri-desktop`. The server keeps
its certificate and private key under `/var/lib/niri-rdp`.

## How the picture is sent

With an NVIDIA card and a client that reads H.264, the card compresses the
picture ([pictures.c](src/pictures.c), [video.c](src/video.c)). In a test at
2880x1800 this took the server from about 4 processor cores to less than 0.1.
Without such a card, above 3840x2304 or 4096x2160 pixels, or when the card fails
or does not answer within a second, the processor takes over and the connection
stays. If the card answers late, the next connection uses it again.

Files in `~/.local/state/niri-settings/` control this. The settings app of the
desktop writes the first one. It applies to the next connection.

| File | Content |
| --- | --- |
| `remote-video` | Missing or empty: the card, with reduced color detail (4:2:0). `full`: the card with full color detail (4:4:4). `off`: the processor. |
| `video-420`, `video-444` | Written by the server. `works` after five minutes of normal use. `broken` when the client never confirmed a picture, or left within a minute of the first one and was back within two minutes for the same kind. 4:2:0, and a kind that has worked before, has to fail twice in a row. A lost network does not count. The server no longer uses a broken kind. Delete the file to try again. |

[yuv.c](gpu/yuv.c) converts the colors on the card. Its compiled form is in
`src/yuv.ptx.h`. Run [gpu/build.sh](gpu/build.sh) with Clang after changing it.

## Remove

Save your work and log out of the niri desktop first. From another session
run these commands as the same user.

```sh
sudo systemctl stop niri-rdp.service
sudo ./uninstall.sh "$USER"
```

Removal checks the account, service state, and installed file checksums.
It preserves user configuration and the certificate directory.
