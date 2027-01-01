# niri-desktop

A Korean-language desktop shell for [niri](https://github.com/YaLTeR/niri).
One GTK process draws the wallpaper, dock, launcher and control center.
Waybar shows workspaces and system status. The settings and wallpaper editors
run on demand. The desktop runs without GNOME Shell.

[한국어 사용법](docs/ko.md) · [Remote desktop](rdp/README.md)

![Window settings and control center in the Korean niri desktop](docs/desktop.png)

*Captured in an isolated niri session with hardware and tray modules hidden.*

## Components

| Component | Implementation |
| --- | --- |
| Wayland compositor | [niri](https://github.com/YaLTeR/niri), Rust, installed separately |
| Dock, launcher, control center, wallpaper and settings | Python 3, PyGObject, GTK 3 and Cairo |
| Top bar and workspace icons | Waybar (C++) with a Python event listener |
| Optional remote desktop | C with FreeRDP 3, Wayland and PAM |

## What you can do

- Search apps, shortcuts and commands together. Typing `ekerl` finds `닫기` even
  if the keyboard is in English mode. Commands open in Ghostty for review.
- Pin apps with **+** on the dock. Drag icons to reorder them. Adjust dock size
  from 70% to 160% under **설정 → 창 → 독 크기**.
- See the apps on each numbered workspace. Multiple windows of the same app
  share one icon.
- Use the browser's native picture-in-picture control to keep a playing
  video in a floating window when switching workspaces. The shell recognizes
  English and Korean PiP titles in Chrome, Chromium and Firefox.
- Control audio, media, Wi-Fi, Bluetooth, brightness and notifications.
- Right-click the wallpaper to choose a picture, adjust the crop or switch
  between six palettes, each with light and dark variants.
- Open **설정** to change display scaling, window layout, pointer and keyboard
  behavior, and the default apps for common file types. Under **화면 → 색상 모드**
  choose light, dark or the system default. Apps with an explicit theme
  preference may keep their own colors.

## Try it

The reference setup uses Ubuntu 26.04, niri 26.12, Waybar 0.15 and Python 3
with GTK 3. Start with a separate Linux account if you already have a desktop
configuration. The installer refuses to replace existing files.

1. Install niri, Waybar, Ghostty, Zsh, Python 3, PyGObject, GTK 3, GTK Layer
   Shell, Pycairo, Pillow, Mako and swaylock. Install Noto Sans CJK KR and
   FiraCode Nerd Font Propo for Korean and the status icons.
2. Clone the repository and run the installer as your desktop user.

```sh
git clone https://github.com/SteelCrab/niri-desktop.git
cd niri-desktop
./install.py --dry-run
./install.py
niri validate -c ~/.config/niri/config.kdl
```

3. Save your work, log out and choose **Niri** at the login screen.

The installer copies the four directories in [config](config/) to
`~/.config` and adds two launchers in `~/.local/share/applications`. It
doesn't install packages, start services or open a network port.

The dock uses the `org.gnome.shell` favorites schema from
`gnome-shell-common`. Changing pinned apps also changes GNOME favorites
for that account. Theme changes update the included Mako and swaylock
configuration and may update the desktop's GTK theme.

### Integrations

| Feature | Components |
| --- | --- |
| GTK on Ubuntu | `python3-gi`, `python3-gi-cairo`, `python3-cairo`, `python3-pil`, `gir1.2-gtk-3.0`, `gir1.2-gtklayershell-0.1` |
| Korean input | IBus, ibus-hangul |
| Sound and media | PipeWire, WirePlumber, pactl, playerctl |
| Devices | NetworkManager, nm-connection-editor, BlueZ, brightnessctl, power-profiles-daemon |
| Session | systemd user services, D-Bus, MATE polkit agent, xwayland-satellite and desktop portals |

## Optional remote desktop

The [RDP server](rdp/) can start a standalone niri session on a physical
seat. It uses FreeRDP 3 and the Linux account's PAM login. Review the
[display profile](config/niri/native.kdl) and [server setup](rdp/README.md)
before enabling it. The server has a separate build and installation step.

## Checks

Run as an ordinary user with the desktop dependencies installed.

```sh
/usr/bin/python3 -B -m unittest discover -s tests -v
niri validate -c config/niri/config.kdl
niri validate -c config/niri/native.kdl
```

Tests use temporary home directories. They cover the installer, launcher,
generated settings, color modes, workspace icons, PiP and animated previews. See the [server checks](rdp/README.md#build-and-test)
for the optional component.

## Attribution

[config.kdl](config/niri/config.kdl) adapts niri's default configuration,
copyright 2024 YaLTeR, under [GPL-3.0-or-later](LICENSES/GPL-3.0-or-later.txt).
The [Wayland protocol definitions](rdp/proto/) include their respective notices.

## Shortcuts

Click the **keyboard icon** in the bottom dock or **단축키 안내** at the bottom
of Settings (**설정**). Hover over a shortcut to preview its action in a
miniature animation. The preview leaves your desktop untouched.
**Super + Shift + /** opens niri's built-in shortcut overlay.

![Hovering over the control center shortcut](docs/hotkeys.png)

### Everyday actions

On a Mac, use Command for Super and Option for Alt. If the client intercepts
a shortcut, try the last column. These alternatives are available only in the
[native RDP profile](config/niri/native.kdl).

| Keys | Action | RDP alternative |
| --- | --- | --- |
| Super + D | Search apps, commands and shortcuts | Ctrl + Alt + D |
| Super + Shift + C | Toggle the control center | |
| Super + T | Open Ghostty | Ctrl + Alt + T |
| Super + Shift + / | Show niri's shortcut overlay | Ctrl + Alt + K |
| Tap Super | Toggle the overview | |
| Super + Q | Close the focused window | Ctrl + Alt + W |
| Super + Shift + F | Toggle fullscreen | Ctrl + Alt + F |
| Super + Alt + L | Lock the screen | |
| Super + Shift + E | Show the logout confirmation | Ctrl + Alt + Q |
| Print Screen | Select an area to capture. Add Ctrl for the whole screen or Alt for the window. | |

### Windows and workspaces

Windows can stack vertically in a column. Moving a column moves every window in it.

| Keys | Action |
| --- | --- |
| Super + ← / → | Focus the column to the left or right |
| Super + ↑ / ↓ | Focus the window above or below |
| Super + Ctrl + arrow | Move the column left or right, or the window up or down |
| Super + F | Toggle maximized column width |
| Super + R | Cycle through preset column widths |
| Super + `-` / `=` | Decrease or increase width by 10%. Add Shift to adjust height. |
| Super + `[` / `]` | Join or split a column on the left or right |
| Super + W | Toggle tabs for the column |
| Super + V | Switch the window between floating and tiled |
| Super + 1–9 | Go to a numbered workspace |
| Super + Ctrl + 1–9 | Send the column to a numbered workspace |
| Super + U / I | Go to the workspace below or above |
| Super + Ctrl + U / I | Send the column to the workspace below or above |
| Super + Shift + arrow | Focus the monitor in that direction |
